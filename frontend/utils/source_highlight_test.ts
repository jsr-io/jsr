// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import {
  deepStrictEqual as assertEquals,
  ok as assert,
} from "node:assert/strict";
import { highlightSourceLines, sourceLanguage } from "./source_highlight.ts";

Deno.test("sourceLanguage maps extensions", () => {
  assertEquals(sourceLanguage("/src/mod.ts"), "typescript");
  assertEquals(sourceLanguage("/a.mjs"), "javascript");
  assertEquals(sourceLanguage("/deno.jsonc"), "json");
  assertEquals(sourceLanguage("/README.md"), "markdown");
  assertEquals(sourceLanguage("/LICENSE"), undefined);
  assertEquals(sourceLanguage("/a.wasm"), undefined);
});

Deno.test("highlights into one standalone line per source line", () => {
  const lines = highlightSourceLines(
    "const a = `x\ny`;\n// done\n",
    "typescript",
    [],
  );
  assertEquals(lines.length, 3);
  for (const line of lines) {
    assert(line.endsWith("\n"), line);
    assertEquals(
      line.match(/<span/g)?.length ?? 0,
      line.match(/<\/span>/g)?.length ?? 0,
      line,
    );
  }
  assert(lines[0].includes('<span class="pl-k">const</span>'), lines[0]);
  assert(lines[2].includes('<span class="pl-c">// done</span>'), lines[2]);
});

Deno.test("does not add a line for a trailing newline", () => {
  assertEquals(highlightSourceLines("a\n", undefined, []), ["a\n"]);
  assertEquals(highlightSourceLines("a", undefined, []), ["a\n"]);
  assertEquals(highlightSourceLines("a\n\n", undefined, []), ["a\n", "\n"]);
});

Deno.test("escapes markup and drops carriage returns", () => {
  assertEquals(
    highlightSourceLines("<a & 'b'>\r\nc", undefined, []),
    ["&lt;a &amp; &#39;b&#39;&gt;\n", "c\n"],
  );
});

Deno.test("wraps linked ranges in anchors inside the highlight", () => {
  const code = 'import { a } from "./a.ts";\n';
  const start = code.indexOf('"./a.ts"');
  const [line] = highlightSourceLines(code, "typescript", [
    { start, end: start + 8, href: "/@scope/pkg/1.0.0/a.ts" },
  ]);
  assert(
    line.includes(
      '<span class="pl-s"><a class="no_color specifierLink" href="/@scope/pkg/1.0.0/a.ts">&quot;./a.ts&quot;</a></span>',
    ),
    line,
  );
  assertEquals(line.match(/<a /g)?.length, 1, line);
});

Deno.test("links spanning tokens and lines stay well-formed", () => {
  const code = 'import "./a.ts";\nimport "./b.ts";';
  const lines = highlightSourceLines(code, "typescript", [
    { start: 0, end: code.length, href: "/x" },
  ]);
  assertEquals(lines.length, 2);
  for (const line of lines) {
    let depth = 0;
    for (const part of line.split("<")) {
      if (part.startsWith("a ")) depth++;
      else if (part.startsWith("/a>")) depth--;
      else if (part.startsWith("/span>")) assertEquals(depth, 0, line);
      assert(depth >= 0, line);
    }
    assertEquals(depth, 0, line);
  }
});

Deno.test("link offsets are UTF-16 code units", () => {
  const code = '// 😀\nimport "./a.ts";';
  const start = code.indexOf('"');
  const lines = highlightSourceLines(code, "typescript", [
    { start, end: start + 8, href: "/a" },
  ]);
  assert(lines[1].includes("&quot;./a.ts&quot;</a>"), lines[1]);
});
