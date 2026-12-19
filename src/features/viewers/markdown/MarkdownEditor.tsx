/**
 * Text editor wrapper of Markdown files: the source editor, a read-only preview, or both,
 * switched from the tab strip or a floating toolbar. The preview renders GFM Markdown
 * (sanitized) and highlights fenced code blocks with the editor's language data.
 */
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
} from "react";
import clsx from "clsx";
import { Text } from "@codemirror/state";
import { useTabErrors, useTabs } from "@/editor/core/controller";
import { call, commands } from "@/platform/ipc";
import { openExternalUrl } from "@/platform/openUrl";
import { editorPrefs } from "@/platform/editorSettings";
import {
  useMarkdownPreviewFontSize,
  useMarkdownPreviewLayout,
  useMarkdownSoftLineBreaks,
} from "@/platform/languageSettings";
import { maybeEditorService, registerFontZoomSurface, usePaneShown } from "@/workbench/contributions";
import { editorsFor } from "@/editor/api";
import { FloatingToolbar, Scrollbar, Spinner, SplitGroup, SplitHandle, SplitPanel, hideNativeScrollbar, selectableText } from "@/ui";
import { setContext } from "@/platform/context";
import { tx } from "@/platform/i18n";
import { wheelZoomStep } from "@/platform/wheelZoom";
import { applyImageZoomWidth, svgDataUrlSize } from "@/ui/svgSize";
import { iconNode } from "@/ui/iconNode";
import { writeClipboardText } from "@/platform/clipboard";
import { notifications } from "@/workbench/contributions";
import { usePreviewSourcePath } from "../usePreviewSourcePath";
import { createPreviewImageLoader, imageUrl } from "../previewImages";
import { mediaBlobUrl } from "../previewMedia";
import { startPreviewHighlight } from "./previewHighlight";
import { headingLine, renderMarkdown, remoteImageUrl, resolveLink } from "./render";
import { pinMarkdownMode, releaseMarkdownMode, useMarkdownMode } from "./modes";
import { MarkdownLayoutActions } from "./MarkdownLayoutActions";
import { useLiveMarkdown } from "./live";
import styles from "./Markdown.module.css";

const SPLIT_STORAGE_KEY = "openidea.markdown.split";
const DEFAULT_SPLIT_LAYOUT = { editor: 50, preview: 50 };

export function MarkdownEditor({
  path,
  tabId,
  children,
  actionsInTabs = false,
}: {
  path: string;
  tabId: string;
  children: ReactNode;
  actionsInTabs?: boolean;
}) {
  const mode = useMarkdownMode(tabId);
  const tabError = useTabErrors((s) => s[tabId]);
  const shown = usePaneShown();
  const stacked = useMarkdownPreviewLayout() === "stacked";
  const sourcePath = usePreviewSourcePath(path, tabId, shown && mode !== "editor");
  useEffect(() => pinMarkdownMode(tabId), [tabId]);
  useEffect(() => () => releaseMarkdownMode(tabId), [tabId]);
  const ref = useRef<HTMLDivElement>(null);
  const editorRef = useRef<HTMLDivElement>(null);

  const active = useTabs((s) => s.panes[s.activePane]?.active === tabId);
  const previewOnly = mode === "preview" && !tabError;

  useLayoutEffect(() => {
    if (!shown || !active || !previewOnly) return;
    setContext("markdownPreviewOnly", true);
    return () => setContext("markdownPreviewOnly", false);
  }, [shown, active, previewOnly]);

  const splitBounds = mode === "split" ? { minSize: "10%", maxSize: "90%" } : {};
  const storageKey = stacked ? `${SPLIT_STORAGE_KEY}.stacked` : SPLIT_STORAGE_KEY;
  if (tabError) {
    return (
      <div ref={ref} className={styles.split}>
        <div ref={editorRef} className={styles.editor}>
          {children}
        </div>
      </div>
    );
  }
  return (
    <div ref={ref} className={clsx(styles.split, styles[`mode-${mode}`])}>
      <SplitGroup
        orientation={stacked ? "vertical" : "horizontal"}
        className={styles.group}
        storageKey={mode === "split" ? storageKey : undefined}
        defaultLayout={mode === "split" ? DEFAULT_SPLIT_LAYOUT : undefined}
      >
        {/* Hidden but mounted in Preview Only (its document backs saves, dirty state, and external sync). */}
        <SplitPanel
          id="editor"
          style={{ overflow: "hidden" }}
          disabled={mode === "preview"}
          {...splitBounds}
        >
          <div ref={editorRef} className={styles.editor}>
            {children}
          </div>
        </SplitPanel>
        {mode === "split" && <SplitHandle aria-label={tx("Resize Markdown preview")} />}
        {mode !== "editor" && (
          <SplitPanel id="preview" style={{ overflow: "hidden" }} {...splitBounds}>
            <MarkdownPreview path={sourcePath} filePath={path} shown={shown} />
          </SplitPanel>
        )}
      </SplitGroup>
      {!actionsInTabs && (
        <FloatingToolbar targetRef={ref}>
          <MarkdownLayoutActions path={path} tabId={tabId} />
        </FloatingToolbar>
      )}
    </div>
  );
}

/** Adds a copy button to each fenced code block, outside the `<pre>` so selection stays clean. */
function attachCodeCopy(pre: HTMLElement, source: string) {
  const parent = pre.parentElement;
  if (parent?.querySelector(`:scope > .${styles.codeCopy}`)) return;
  const button = document.createElement("button");
  button.type = "button";
  button.className = styles.codeCopy!;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const setCopied = (copied: boolean) => {
    const label = copied ? tx("Copied") + "!" : tx("Copy Code");
    button.title = label;
    button.setAttribute("aria-label", label);
    button.replaceChildren(iconNode(copied ? "check" : "copy", 14));
    button.toggleAttribute("data-copied", copied);
  };
  setCopied(false);
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    void writeClipboardText(source.replace(/^\s*\n/, "").trimEnd()).then(
      () => {
        clearTimeout(timer);
        setCopied(true);
        timer = setTimeout(() => setCopied(false), 1500);
      },
      (error: unknown) => {
        notifications().notify({
          level: "error",
          title: tx("Cannot access the clipboard"),
          body: error instanceof Error ? error.message : String(error),
        });
      },
    );
  });
  const block = document.createElement("div");
  block.className = styles.codeBlock!;
  pre.replaceWith(block);
  block.append(pre, button);
}

function MarkdownPreview({ path, filePath, shown }: { path: string; filePath: string; shown: boolean }) {
  const source = useLiveMarkdown((s) => s[path]);
  const text = source ?? Text.empty;
  const fontSize = useMarkdownPreviewFontSize();
  const breaks = useMarkdownSoftLineBreaks() === "break";
  const [zoom, setZoom] = useState(0);
  const zoomScale = Number((Math.max(4, fontSize + zoom) / fontSize).toFixed(4));
  const [contentHeight, setContentHeight] = useState(0);
  const [ready, setReady] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const approvedRemoteImages = useRef(new Set<string>());
  const highlightedCode = useRef(new WeakSet<HTMLElement>()).current;

  useEffect(() => {
    approvedRemoteImages.current.clear();
  }, [path]);

  const html = useMemo(() => renderMarkdown(text.toString(), breaks), [text, breaks]);

  useLayoutEffect(() => {
    const root = ref.current;
    if (!root || !shown) return;
    root.innerHTML = html;
    root.querySelectorAll<HTMLElement>("pre > code").forEach((code) => {
      const pre = code.parentElement!;
      attachCodeCopy(pre, (code.textContent ?? "").replace(/\n+$/, ""));
    });
    const highlighting = startPreviewHighlight(root, highlightedCode);
    setContentHeight(root.scrollHeight);
    setReady(true);
    return () => {
      highlighting.dispose();
    };
  }, [html, shown, highlightedCode]);

  // Load preview images and audio/video from local files; remote images are opt-in.
  useEffect(() => {
    const root = ref.current;
    if (!root || !shown) return;
    let live = true;
    const images = createPreviewImageLoader(
      (img, url) => {
        img.classList.remove(styles.blocked!);
        img.removeAttribute("title");
        img.onerror = null;
        img.onload = () => {
          if (!live) return;
          if (!img.hasAttribute("data-natural-width") && img.naturalWidth > 0 && img.naturalHeight > 0) {
            applyImageZoomWidth(img, { w: img.naturalWidth, h: img.naturalHeight }, img);
          }
          setContentHeight(root.scrollHeight);
        };
        img.src = url;
        if (!img.hasAttribute("data-natural-width") && img.complete && img.naturalWidth > 0 && img.naturalHeight > 0) {
          applyImageZoomWidth(img, { w: img.naturalWidth, h: img.naturalHeight }, img);
        }
      },
      (img) => {
        img.removeAttribute("src");
        img.classList.add(styles.blocked!);
      },
    );
    const held: HTMLButtonElement[] = [];
    const loadRemoteImage = (img: HTMLImageElement, url: string) => {
      img.classList.remove(styles.blocked!);
      img.removeAttribute("title");
      img.setAttribute("referrerpolicy", "no-referrer");
      img.onload = () => {
        if (!live) return;
        if (!img.hasAttribute("data-natural-width") && img.naturalWidth > 0 && img.naturalHeight > 0) {
          applyImageZoomWidth(img, { w: img.naturalWidth, h: img.naturalHeight }, img);
        }
        setContentHeight(root.scrollHeight);
      };
      img.onerror = () => {
        if (!live) return;
        img.removeAttribute("src");
        img.classList.add(styles.blocked!);
        img.title = tx`Unable to load image: ${url}`;
      };
      img.src = url;
    };
    const imgs = [...root.querySelectorAll<HTMLImageElement>("img[data-src]")];
    for (const img of imgs) {
      const src = img.dataset.src ?? "";
      if (/^data:image\//i.test(src)) {
        img.src = src;
        const svgSize = svgDataUrlSize(src);
        if (svgSize) applyImageZoomWidth(img, svgSize, img);
        continue;
      }
      const target = resolveLink(filePath, src);
      if (target?.kind === "file") {
        images.load(img, target.path);
        continue;
      }
      const remote = remoteImageUrl(src);
      if (!remote) {
        img.classList.add(styles.blocked!);
        img.title = tx("Remote images are not loaded");
        continue;
      }
      if (approvedRemoteImages.current.has(remote.url)) {
        loadRemoteImage(img, remote.url);
        continue;
      }
      const load = document.createElement("button");
      load.type = "button";
      load.className = styles.loadImage!;
      load.textContent = tx`Load image from ${remote.host}`;
      load.title = remote.url;
      load.onclick = (e) => {
        e.preventDefault();
        e.stopPropagation();
        if (!live) return;
        approvedRemoteImages.current.add(remote.url);
        load.remove();
        img.hidden = false;
        loadRemoteImage(img, remote.url);
      };
      img.hidden = true;
      img.before(load);
      held.push(load);
    }
    for (const media of [...root.querySelectorAll<HTMLMediaElement>("video[data-src], audio[data-src]")]) {
      const src = media.dataset.src ?? "";
      if (/^data:(?:video|audio)\//i.test(src)) {
        if (!media.getAttribute("preload")) media.preload = "metadata";
        media.src = src;
        continue;
      }
      const target = resolveLink(filePath, src);
      if (target?.kind !== "file") {
        media.classList.add(styles.blocked!);
        media.title = "Remote media is not loaded";
        continue;
      }
      void mediaBlobUrl(target.path).then(
        (blobUrl) => {
          if (!live) return;
          if (!media.getAttribute("preload")) media.preload = "metadata";
          media.src = blobUrl;
          setContentHeight(root.scrollHeight);
        },
        () => live && media.classList.add(styles.blocked!),
      );
    }
    root.querySelectorAll<HTMLVideoElement>("video[data-poster]").forEach((video) => {
      const poster = video.dataset.poster ?? "";
      if (/^data:image\//i.test(poster)) {
        video.poster = poster;
        return;
      }
      const target = resolveLink(filePath, poster);
      if (target?.kind !== "file") return;
      void imageUrl(target.path).then((url) => {
        if (live) video.poster = url;
      });
    });
    return () => {
      live = false;
      images.dispose();
      for (const load of held) load.remove();
      for (const img of imgs) {
        img.onload = null;
        img.onerror = null;
      }
    };
  }, [filePath, html, shown]);

  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const measure = () => setContentHeight(root.scrollHeight);
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(measure) : null;
    observer?.observe(root);
    return () => observer?.disconnect();
  }, []);

  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const onWheel = (e: WheelEvent) => {
      if (!editorPrefs().general.wheelZoom) return;
      const step = wheelZoomStep(e);
      if (step === null) return;
      e.preventDefault();
      e.stopPropagation();
      if (step) setZoom((z) => Math.max(-8, Math.min(24, z + step * 2)));
    };
    root.addEventListener("wheel", onWheel, { capture: true, passive: false });
    const release = registerFontZoomSurface(root, (delta) => {
      setZoom((z) => (delta === 0 ? 0 : Math.max(-8, Math.min(24, z + delta * 2))));
    });
    return () => {
      root.removeEventListener("wheel", onWheel, { capture: true });
      release();
      const focused = document.activeElement;
      if (!focused || focused === document.body || root.contains(focused)) {
        setContext("markdownPreviewFocus", false);
        setContext("markdownPreviewShortcutFocus", false);
      }
    };
  }, []);

  const onClick = useCallback(
    (e: MouseEvent) => {
      if (e.defaultPrevented || e.button !== 0) return;
      const el = e.target instanceof Element ? e.target : e.target instanceof Node ? e.target.parentElement : null;
      const a = el?.closest<HTMLAnchorElement>("a[href]");
      if (!a) return;
      e.preventDefault();
      const target = resolveLink(filePath, a.getAttribute("href") ?? "");
      if (!target) return;
      if (target.kind === "external") {
        void openExternalUrl(target.url).catch(() => {});
        return;
      }
      const root = ref.current;
      if (target.kind === "anchor") {
        const anchor =
          root?.querySelector<HTMLElement>(`[id="${CSS.escape(target.id)}"]`) ??
          root?.querySelector<HTMLElement>(`[id="${CSS.escape("user-content-" + target.id)}"]`);
        anchor?.scrollIntoView();
        return;
      }
      if (target.path === filePath && target.anchor && root) {
        const anchor =
          root.querySelector<HTMLElement>(`[id="${CSS.escape(target.anchor)}"]`) ??
          root.querySelector<HTMLElement>(`[id="${CSS.escape("user-content-" + target.anchor)}"]`);
        if (anchor) {
          anchor.scrollIntoView();
          return;
        }
      }
      void (async () => {
        let line = target.line;
        if (line === undefined && target.anchor) {
          const open = editorsFor(target.path)[0];
          const doc = open
            ? open.view.state.doc.toString()
            : await call(commands.fsReadText(target.path)).catch(() => null);
          if (doc !== null) line = headingLine(doc, target.anchor) ?? undefined;
        }
        await maybeEditorService()?.openFile(target.path, {
          focus: true,
          ...(line !== undefined ? { selection: { line, col: 0 } } : {}),
        });
      })();
    },
    [filePath],
  );

  return (
    <div className={styles.previewStack}>
      <div className={styles.previewPane}>
        <div
          ref={ref}
          className={clsx(styles.preview, hideNativeScrollbar, shown && selectableText)}
          style={
            {
              "--markdown-preview-font-size": `${fontSize}px`,
              "--markdown-font-zoom": `${zoom}px`,
              "--markdown-zoom-scale": String(zoomScale),
            } as CSSProperties
          }
          role="document"
          aria-label={tx("Markdown preview")}
          aria-busy={!ready}
          tabIndex={-1}
          onFocus={() => {
            setContext("markdownPreviewFocus", true);
            setContext("markdownPreviewShortcutFocus", true);
          }}
          onBlur={(e) => {
            if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
            setContext("markdownPreviewFocus", false);
            setContext("markdownPreviewShortcutFocus", false);
          }}
          onClick={onClick}
        />
        {!ready && (
          <div className={styles.previewStatus} role="status">
            <Spinner label={tx("Loading")} />
          </div>
        )}
        <Scrollbar target={ref} contentHeight={contentHeight} />
      </div>
    </div>
  );
}
