/** Live Markdown source for the preview: an editor contribution publishes each file's document. */
import { Text } from "@codemirror/state";
import { ViewPlugin, type EditorView, type ViewUpdate } from "@codemirror/view";
import { create } from "zustand";
import { onEditorEvent, registerEditorContribution } from "@/editor/api";
import { isMarkdownRevision } from "../fileKinds";

const TEXT_DELAY = 120;

export const useLiveMarkdown = create<Record<string, Text | undefined>>(() => ({}));

function publish(path: string, text: Text) {
  if (useLiveMarkdown.getState()[path] === text) return;
  useLiveMarkdown.setState({ [path]: text });
}

export function markdownLivePlugin(path: string) {
  return ViewPlugin.fromClass(
    class {
      private timer: ReturnType<typeof setTimeout> | undefined;

      constructor(private view: EditorView) {
        publish(path, view.state.doc);
      }

      update(u: ViewUpdate) {
        if (!u.docChanged) return;
        clearTimeout(this.timer);
        this.timer = setTimeout(() => publish(path, this.view.state.doc), TEXT_DELAY);
      }

      destroy() {
        clearTimeout(this.timer);
        publish(path, this.view.state.doc);
      }
    },
  );
}

export function registerMarkdownLiveSource(): () => void {
  const unregister = registerEditorContribution({
    id: "viewers.markdownLive",
    // The document's language: contributions are rebuilt when File Types change it.
    extensions: (ctx) =>
      (ctx.virtual ? isMarkdownRevision(ctx.path) : ctx.language === "markdown" || ctx.language === "mdx")
        ? [markdownLivePlugin(ctx.path)]
        : [],
  });
  const unsubscribe = onEditorEvent((event) => {
    if (event.type !== "docClosed") return;
    const { path } = event;
    useLiveMarkdown.setState((state) => {
      if (!(path in state)) return state;
      const next = { ...state };
      delete next[path];
      return next;
    }, true);
  });
  return () => {
    unsubscribe();
    unregister();
  };
}
