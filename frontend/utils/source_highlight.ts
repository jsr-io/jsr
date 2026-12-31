// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import Prism from "prismjs";
import "prismjs/components/prism-typescript.js";
import "prismjs/components/prism-jsx.js";
import "prismjs/components/prism-tsx.js";
import "prismjs/components/prism-json.js";
import "prismjs/components/prism-bash.js";
import "prismjs/components/prism-markdown.js";
import "prismjs/components/prism-rust.js";
import "prismjs/components/prism-toml.js";
import "prismjs/components/prism-yaml.js";
import "prismjs/components/prism-c.js";
import "prismjs/components/prism-regex.js";
import type { SourceLink } from "./api_types.ts";

const LANGUAGES: Record<string, string> = {
  javascript: "javascript",
  typescript: "typescript",
  rust: "rust",
  regex: "regex",
  js: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "jsx",
  ts: "typescript",
  mts: "typescript",
  cts: "typescript",
  tsx: "tsx",
  json: "json",
  jsonc: "json",
  css: "css",
  md: "markdown",
  markdown: "markdown",
  xml: "markup",
  dtd: "markup",
  html: "markup",
  rs: "rust",
  sh: "bash",
  bash: "bash",
  toml: "toml",
  yaml: "yaml",
  yml: "yaml",
  c: "c",
  h: "c",
};

const CLASSES: Record<string, string> = {
  comment: "pl-c",
  prolog: "pl-c",
  doctype: "pl-c",
  cdata: "pl-c",
  keyword: "pl-k",
  rule: "pl-k",
  atrule: "pl-k",
  important: "pl-k",
  string: "pl-s",
  char: "pl-s",
  "template-string": "pl-s",
  "attr-value": "pl-s",
  url: "pl-s",
  regex: "pl-s",
  interpolation: "pl-s1",
  number: "pl-c1",
  boolean: "pl-c1",
  constant: "pl-c1",
  operator: "pl-c1",
  property: "pl-c1",
  "attr-name": "pl-c1",
  symbol: "pl-c1",
  entity: "pl-c1",
  key: "pl-c1",
  function: "pl-en",
  "function-variable": "pl-en",
  "class-name": "pl-smi",
  builtin: "pl-smi",
  tag: "pl-ent",
  selector: "pl-ent",
};

interface Segment {
  text: string;
  classes: string[];
}

export function sourceLanguage(path: string): string | undefined {
  const name = path.slice(path.lastIndexOf("/") + 1);
  const dot = name.lastIndexOf(".");
  if (dot === -1) return undefined;
  return LANGUAGES[name.slice(dot + 1).toLowerCase()];
}

function classFor(token: Prism.Token): string | undefined {
  if (CLASSES[token.type]) return CLASSES[token.type];
  const aliases = typeof token.alias === "string"
    ? [token.alias]
    : token.alias ?? [];
  for (const alias of aliases) {
    if (CLASSES[alias]) return CLASSES[alias];
  }
  return undefined;
}

function flatten(
  stream: Prism.TokenStream,
  classes: string[],
  out: Segment[],
) {
  if (typeof stream === "string") {
    out.push({ text: stream, classes });
    return;
  }
  if (!Array.isArray(stream)) {
    const cls = classFor(stream);
    flatten(stream.content, cls ? [...classes, cls] : classes, out);
    return;
  }
  for (const token of stream) flatten(token, classes, out);
}

function escape(text: string): string {
  return text.replace(/[&<>"'\r]/g, (c) => {
    switch (c) {
      case "&":
        return "&amp;";
      case "<":
        return "&lt;";
      case ">":
        return "&gt;";
      case '"':
        return "&quot;";
      case "'":
        return "&#39;";
      default:
        return "";
    }
  });
}

function wrap(classes: string[], link: SourceLink | undefined, text: string) {
  let html = escape(text);
  if (link) {
    html = `<a class="no_color specifierLink" href="${
      escape(link.href)
    }">${html}</a>`;
  }
  for (let i = classes.length - 1; i >= 0; i--) {
    html = `<span class="${classes[i]}">${html}</span>`;
  }
  return html;
}

const MAX_HIGHLIGHT_LENGTH = 128 * 1024;

export function highlightSourceLines(
  content: string,
  language: string | undefined,
  links: SourceLink[],
): string[] {
  const grammar = language && content.length <= MAX_HIGHLIGHT_LENGTH
    ? Prism.languages[language]
    : undefined;
  const segments: Segment[] = [];
  flatten(
    grammar ? Prism.tokenize(content, grammar) : content,
    [],
    segments,
  );

  const lines: string[] = [];
  let line = "";
  let pos = 0;
  let next = 0;

  for (const { text, classes } of segments) {
    let i = 0;
    while (i < text.length) {
      const at = pos + i;
      while (next < links.length && links[next].end <= at) next++;
      const upcoming = links[next];
      const link = upcoming && upcoming.start <= at ? upcoming : undefined;

      let stop = text.length;
      if (link) stop = Math.min(stop, link.end - pos);
      else if (upcoming) stop = Math.min(stop, upcoming.start - pos);
      const newline = text.indexOf("\n", i);
      const endsLine = newline !== -1 && newline < stop;
      if (endsLine) stop = newline;

      if (stop > i) line += wrap(classes, link, text.slice(i, stop));
      if (endsLine) {
        lines.push(line + "\n");
        line = "";
        i = stop + 1;
      } else {
        i = stop;
      }
    }
    pos += text.length;
  }

  if (line) lines.push(line + "\n");
  return lines;
}

const ENTITIES: Record<string, string> = {
  amp: "&",
  lt: "<",
  gt: ">",
  quot: '"',
  apos: "'",
  nbsp: "\u00a0",
};

function decodeEntities(html: string): string {
  return html.replace(/&(#x[0-9a-f]+|#[0-9]+|[a-z]+);/gi, (entity, name) => {
    if (name[0] === "#") {
      const code = name[1] === "x" || name[1] === "X"
        ? parseInt(name.slice(2), 16)
        : parseInt(name.slice(1), 10);
      return String.fromCodePoint(code);
    }
    return ENTITIES[name.toLowerCase()] ?? entity;
  });
}

const CODE_BLOCK =
  /<pre class="highlight"><code data-lang="([^"]+)">([\s\S]*?)<\/code>/g;

export function highlightCodeBlocks(html: string): string {
  if (!html.includes('<pre class="highlight"><code data-lang="')) return html;
  return html.replace(CODE_BLOCK, (block, lang: string, code: string) => {
    const language = LANGUAGES[lang.toLowerCase()];
    if (!language) return block;
    const highlighted = highlightSourceLines(
      decodeEntities(code),
      language,
      [],
    ).join("");
    return `<pre class="highlight"><code data-lang="${lang}">${highlighted}</code>`;
  });
}

export function highlightDocs<T>(value: T): T {
  if (typeof value === "string") {
    return highlightCodeBlocks(value) as T;
  }
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) value[i] = highlightDocs(value[i]);
    return value;
  }
  if (value !== null && typeof value === "object") {
    const record = value as Record<string, unknown>;
    for (const key in record) record[key] = highlightDocs(record[key]);
  }
  return value;
}
