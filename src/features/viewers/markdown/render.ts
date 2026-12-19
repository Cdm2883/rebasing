/**
 * Markdown → sanitized HTML for the read-only preview: GFM via `marked`, footnotes,
 * YAML front matter as a table, and top-level blocks wrapped with their 0-based
 * source line (`data-line`) for scroll sync. Images keep their source in `data-src`
 * and are loaded by the preview (local files through the backend, as the CSP blocks
 * file URLs). Fenced code blocks are highlighted by the preview.
 */
import { Marked, Renderer, type Token, type Tokens, type TokensList } from "marked";
import { opensOtherShare } from "@/platform/paths";
import { footnoteExtension, renderFootnotes } from "./footnotes";

export const ANCHOR_PREFIX = "user-content-";

const escapeHtml = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

const defaultRenderer = new Renderer();
const listItemLines = new WeakMap<Tokens.ListItem, number>();

const previewParsers = new Map<string, Marked>();

function parserFor(source: string, breaks = false): Marked {
  const footnotes = source.includes("[^");
  const key = `${breaks}:${footnotes}`;
  let parser = previewParsers.get(key);
  if (!parser) {
    parser = previewParser(breaks, footnotes);
    previewParsers.set(key, parser);
  }
  return parser;
}

function previewParser(breaks: boolean, footnotes: boolean): Marked {
  return new Marked({
    gfm: true,
    breaks,
    renderer: {
      listitem(item) {
        const line = listItemLines.get(item);
        if (line === undefined) return false;
        const html = defaultRenderer.listitem.call(this, item);
        return html.replace(/^<li>/, `<li data-markdown-line-offset="${line}">`);
      },
    },
  }).use(footnoteExtension(ANCHOR_PREFIX, footnotes));
}

/** Whether the webview would read `value` as an address on another host: it drops blanks and takes `\` for `/`. */
const namesHost = (value: string) =>
  /^(https?:|[\\/]{2})/i.test([...value].filter((c) => c.charCodeAt(0) > 32).join(""));

const FORBID_TAGS: Record<string, true> = {
  style: true,
  form: true,
  script: true,
  iframe: true,
  object: true,
  embed: true,
  link: true,
  meta: true,
  base: true,
  source: true,
  track: true,
};
const ALLOWED_SCHEMES: Record<string, true> = { http: true, https: true, mailto: true, tel: true, file: true };

function safeHref(value: string): boolean {
  const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(value.trim())?.[1]?.toLowerCase();
  return !scheme || ALLOWED_SCHEMES[scheme] === true;
}

function sanitizeElement(el: Element) {
  if (FORBID_TAGS[el.tagName.toLowerCase()]) {
    el.remove();
    return;
  }
  for (const { name, value } of [...el.attributes]) {
    const lower = name.toLowerCase();
    if (lower.startsWith("on") || lower === "style" || lower === "srcset") {
      el.removeAttribute(name);
      continue;
    }
    if (lower === "href" && el.tagName === "A") {
      if (!safeHref(value)) el.removeAttribute("href");
      continue;
    }
    if (lower === "src" && el.tagName === "IMG") {
      el.removeAttribute(name);
      if (value) el.setAttribute("data-src", value);
      continue;
    }
    if (lower === "src" && (el.tagName === "VIDEO" || el.tagName === "AUDIO")) {
      el.removeAttribute(name);
      if (value) el.setAttribute("data-src", value);
      continue;
    }
    if (lower === "poster" && el.tagName === "VIDEO") {
      el.removeAttribute(name);
      if (value) el.setAttribute("data-poster", value);
      continue;
    }
    if (lower === "alt" || lower === "title") continue;
    if (namesHost(value)) el.removeAttribute(name);
  }
  if (el.tagName === "A" && el.getAttribute("href")) el.setAttribute("rel", "noopener noreferrer");
  for (const child of [...el.children]) sanitizeElement(child);
}

/** Sanitizes `dirty` HTML in an inert template: no scripts, styles, forms or loads from other hosts. */
function sanitizeHtml(dirty: string): string {
  const template = document.createElement("template");
  template.innerHTML = dirty;
  for (const child of [...template.content.children]) sanitizeElement(child);
  return template.innerHTML;
}

/** GitHub-style heading anchor: lower case, punctuation dropped, spaces → dashes. */
function slugify(text: string): string {
  return text
    .trim()
    .toLowerCase()
    .replace(/<[^>]*>/g, "")
    .replace(/[^\p{L}\p{N}\s_-]/gu, "")
    .replace(/\s/g, "-");
}

/** Reserve an unused heading slug, including suffixes claimed by earlier headings. */
function uniqueHeadingSlug(slugs: Map<string, number>, base: string): string {
  let suffix = slugs.get(base) ?? 0;
  let id = base;
  while (slugs.has(id)) id = `${base}-${++suffix}`;
  slugs.set(base, suffix);
  slugs.set(id, 0);
  return id;
}

const countLines = (s: string) => {
  let n = 0;
  for (let i = s.indexOf("\n"); i >= 0; i = s.indexOf("\n", i + 1)) n++;
  return n;
};

function markListItems(list: Tokens.List, start: number) {
  let line = start;
  for (const item of list.items) {
    listItemLines.set(item, line);
    let cursor = 0;
    for (const token of item.tokens) {
      const index = item.text.indexOf(token.raw, cursor);
      if (index < 0) break;
      if (token.type === "list") markListItems(token as Tokens.List, line + countLines(item.text.slice(0, index)));
      cursor = index + token.raw.length;
    }
    line += countLines(item.raw);
  }
}

/** The YAML front matter at the start of `text`: its top-level fields and how many lines it spans. */
function frontMatter(text: string): { fields: [string, string][]; lines: number } | null {
  const m = /^---[ \t]*\r?\n([\s\S]*?)\r?\n(?:---|\.\.\.)[ \t]*(?:\r?\n|$)/.exec(text);
  if (!m) return null;
  const fields: [string, string][] = [];
  for (const raw of m[1]!.split(/\r?\n/)) {
    const field = /^([^\s#:-][^:]*?):(?:[ \t]+(.*))?$/.exec(raw);
    if (field) fields.push([field[1]!.trim(), (field[2] ?? "").trim()]);
    else if (raw.trim() && !raw.trimStart().startsWith("#")) {
      const last = fields.at(-1);
      if (!last || !/^[\s-]/.test(raw)) return null;
      last[1] = last[1] ? `${last[1]}\n${raw}` : raw;
    }
  }
  return fields.length ? { fields, lines: countLines(m[0]) + (m[0].endsWith("\n") ? 0 : 1) } : null;
}

function dedent(text: string): string {
  const lines = text.split("\n");
  const indent = Math.min(...lines.filter((l) => l.trim()).map((l) => /^ */.exec(l)![0].length));
  return lines.map((l) => l.slice(indent)).join("\n");
}

function frontMatterTable(fields: readonly [string, string][]): string {
  const rows = fields.map(([key, value]) => {
    const shown = value.includes("\n")
      ? `<pre>${escapeHtml(dedent(value.replace(/^\n+/, "")))}</pre>`
      : escapeHtml(value);
    return `<tr><th>${escapeHtml(key)}</th><td>${shown}</td></tr>`;
  });
  return `<table data-front-matter=""><tbody>${rows.join("")}</tbody></table>`;
}

// Containers whose open and close tags may sit in separate HTML blocks with Markdown between them.
const CONTAINER_TAGS: Record<string, true> = {
  article: true,
  aside: true,
  blockquote: true,
  center: true,
  details: true,
  div: true,
  dl: true,
  figure: true,
  footer: true,
  header: true,
  main: true,
  nav: true,
  ol: true,
  section: true,
  table: true,
  ul: true,
};
const TAG = /<(\/?)([a-zA-Z][\w-]*)(?:"[^"]*"|'[^']*'|[^'">])*?(\/?)>/g;

/** Applies the container tags an HTML block opens and closes to `open`, the stack of unclosed ones. */
function trackContainers(raw: string, open: string[]) {
  for (const [, closing, name, selfClosing] of raw.replace(/<!--[\s\S]*?(?:-->|$)/g, "").matchAll(TAG)) {
    const tag = name!.toLowerCase();
    if (!CONTAINER_TAGS[tag] || selfClosing) continue;
    if (!closing) open.push(tag);
    else if (open.includes(tag)) open.length = open.lastIndexOf(tag);
  }
}

function wrapBlock(start: number, endLine: number, html: string): string {
  return `<div data-line="${start}" data-end-line="${endLine}">${html}</div>`;
}

/**
 * Sanitized, line-wrapped HTML of `text`: each top-level block is a
 * `<div data-line data-end-line>` so the preview can map scroll and click to source lines.
 */
export function renderMarkdown(text: string, breaks = false): string {
  const front = frontMatter(text);
  const body = front ? text.split("\n").slice(front.lines).join("\n") : text;
  const parser = parserFor(body, breaks);
  const tokens: TokensList = parser.lexer(body);
  const slugs = new Map<string, number>();
  let line = front?.lines ?? 0;
  const out: string[] = [];
  if (front) out.push(sanitizeHtml(wrapBlock(0, front.lines, frontMatterTable(front.fields))));
  const open: string[] = [];
  let group: { line: number; endLine: number; html: string } | null = null;
  for (const token of tokens) {
    const start = line;
    line += countLines(token.raw);
    if (token.type === "space" || token.type === "footnoteDefinition") continue;
    if (token.type === "list" && !open.length) markListItems(token as Tokens.List, 0);
    const list = Object.assign([token], { links: tokens.links }) as TokensList;
    let html = parser.parser(list);
    if (token.type === "table") html = html.replace(/^<table>/, '<table data-markdown-table="">');
    if (token.type === "heading") {
      const id = uniqueHeadingSlug(slugs, slugify((token as Token & { text: string }).text));
      html = html.replace(/^<h(\d)>/, `<h$1 id="${ANCHOR_PREFIX}${id}">`);
    }
    group ??= { line: start, endLine: start, html: "" };
    group.endLine = start + countLines(token.raw.trimEnd()) + 1;
    group.html += html;
    if (token.type === "html") trackContainers(token.raw, open);
    if (open.length) continue;
    out.push(sanitizeHtml(wrapBlock(group.line, group.endLine, group.html)));
    group = null;
  }
  if (group) out.push(sanitizeHtml(wrapBlock(group.line, group.endLine, group.html)));
  const footnotes = renderFootnotes(parser, tokens);
  if (footnotes) {
    const end = countLines(text);
    out.push(sanitizeHtml(wrapBlock(end, end + 1, footnotes)));
  }
  return out.join("");
}

/**
 * 0-based source line of the heading the preview gives the anchor `anchor` (with or without
 * {@link ANCHOR_PREFIX}), or null when no heading has it. Lets a link to another file open at
 * that heading.
 */
export function headingLine(text: string, anchor: string): number | null {
  const want = slugify(anchor.startsWith(ANCHOR_PREFIX) ? anchor.slice(ANCHOR_PREFIX.length) : anchor);
  if (!want) return null;
  const front = frontMatter(text);
  const body = front ? text.split("\n").slice(front.lines).join("\n") : text;
  const slugs = new Map<string, number>();
  let line = front?.lines ?? 0;
  for (const token of parserFor(body).lexer(body)) {
    if (
      token.type === "heading" &&
      uniqueHeadingSlug(slugs, slugify((token as Token & { text: string }).text)) === want
    )
      return line;
    line += countLines(token.raw);
  }
  return null;
}

export type LinkTarget =
  | { kind: "external"; url: string }
  | { kind: "anchor"; id: string }
  | { kind: "file"; path: string; anchor?: string; line?: number };

/** Directory of `file` (forward slashes). */
const dirOf = (file: string) => file.slice(0, Math.max(0, file.lastIndexOf("/")));

/** Joins `rel` onto `dir`, resolving `.` / `..`. Absolute `rel` (`/…` or `C:/…`) is kept. */
function joinPath(dir: string, rel: string): string {
  const parts = (rel.startsWith("/") || /^[A-Za-z]:\//.test(rel) ? rel : `${dir}/${rel}`).split("/");
  const out: string[] = [];
  for (const p of parts) {
    if (p === "..") {
      if (out.length > 1) out.pop();
    } else if (p !== "." && (p !== "" || out.length === 0)) out.push(p);
  }
  return out.join("/") || "/";
}

/** `decodeURIComponent`, or `s` as written when it isn't valid percent-encoding (raw HTML keeps `50%off.png`). */
function decodeLenient(s: string): string {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

/** Normalizes an http(s) or protocol-relative image URL for opt-in remote loading, or null otherwise. */
export function remoteImageUrl(source: string): { url: string; host: string } | null {
  const src = source.trim();
  if (!src || [...src].some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127)) return null;
  if (!/^https?:\/\//i.test(src) && !src.startsWith("//")) return null;
  const candidate = src.startsWith("//") ? `https:${src}` : src;
  try {
    const parsed = new URL(candidate);
    if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.host) return null;
    return { url: parsed.href, host: parsed.host };
  } catch {
    return null;
  }
}

/** Where a link in the Markdown file `file` points. */
export function resolveLink(file: string, href: string): LinkTarget | null {
  const h = href.trim();
  if (!h) return null;
  if (/^(https?|mailto):/i.test(h)) return { kind: "external", url: h };
  if (h.startsWith("#")) return { kind: "anchor", id: decodeLenient(h.slice(1)) };
  // A draft has no filesystem location against which to resolve links or load media.
  if (!file) return null;
  let rest = h;
  if (/^file:\/\//i.test(rest)) rest = rest.replace(/^file:\/\//i, "");
  else if (/^[a-z][a-z0-9+.-]*:/i.test(rest)) return null;
  const hash = rest.indexOf("#");
  const fragment = hash >= 0 ? decodeLenient(rest.slice(hash + 1)) : undefined;
  const pathPart = decodeLenient((hash >= 0 ? rest.slice(0, hash) : rest).replace(/\?.*$/, ""));
  const path = pathPart ? joinPath(dirOf(file), pathPart) : file;
  if (pathPart && opensOtherShare(path, pathPart, file)) return null;
  const lineMatch = fragment ? /^L(\d+)/.exec(fragment) : null;
  if (lineMatch) return { kind: "file", path, line: Math.max(0, Number(lineMatch[1]) - 1) };
  return { kind: "file", path, ...(fragment ? { anchor: fragment } : {}) };
}
