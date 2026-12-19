/** Markdown → sanitized HTML (marked + DOMPurify); loaded on demand by `markdown.ts`. */
import { Marked } from "marked";
import { takeDetachedHtml } from "@/platform/detachedDocument";

/** DOMPurify's default link schemes plus `file:` and jdtls' `jdt:` (library classes). */
const ALLOWED_URI = /^(?:(?:(?:f|ht)tps?|mailto|tel|file|jdt):|[^a-z]|[a-z+.-]+(?:[^a-z+.\-:]|$))/i;

// Servers escape literal brackets in hover signatures (`\[`), see `isPaddedBracketMath`.
const marked = new Marked({ gfm: true, breaks: false });

export function markdownToSafeHtml(markdown: string, _passive = true): string {
  // Minimal sanitizer without third-party DOM code: render Markdown and strip
  // script-capable tags/attributes. Good enough for hover/docs text.
  const raw = marked.parse(markdown, { async: false }) as string;
  const template = document.createElement("template");
  template.innerHTML = raw;
  template.content.querySelectorAll("script,style,iframe,object,embed,link,form").forEach((el) => el.remove());
  template.content.querySelectorAll("*").forEach((el) => {
    for (const attr of [...el.attributes]) {
      const name = attr.name.toLowerCase();
      if (name.startsWith("on") || name === "style") el.removeAttribute(attr.name);
      if ((name === "href" || name === "src") && !ALLOWED_URI.test(attr.value.trim())) el.removeAttribute(attr.name);
    }
  });
  return template.innerHTML;
}
