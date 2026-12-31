// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { dirname, join } from "@std/path";
import { encodeHex } from "@std/encoding/hex";
import { TarStream, type TarStreamInput } from "@std/tar/tar-stream";
import { PERF_DIR } from "./results.ts";

export const PACKAGE_PREFIX = "cli-e2e-perf-";
export const DEP_PACKAGE = `${PACKAGE_PREFIX}dep`;
export const DEP_VERSIONS = 150;
const DEP_EXPORTS = 300;

const REAL_PACKAGES = [
  { name: "postext", source: "@postext/postext", version: "1.139.5" },
  { name: "denext", source: "@denext/denext", version: "4.32.1" },
];

export interface CorpusCase {
  name: string;
  package: string;
  file: string;
  configFile: string;
  inputFiles: number;
  inputBytes: number;
  source?: string;
}

export interface CorpusSeed {
  package: string;
  file: string;
  configFile: string;
  versions: string[];
}

export interface CorpusManifest {
  scope: string;
  cases: CorpusCase[];
  seeds: CorpusSeed[];
}

type Files = Map<string, string | Uint8Array<ArrayBuffer>>;

function config(
  scope: string,
  name: string,
  exports: Record<string, string>,
  extra: Record<string, unknown> = {},
): string {
  return JSON.stringify(
    { name: `@${scope}/${name}`, license: "MIT", exports, ...extra },
    null,
    2,
  );
}

function small(scope: string): Files {
  const files: Files = new Map();
  files.set(
    "/jsr.json",
    config(scope, `${PACKAGE_PREFIX}small`, { ".": "./mod.ts" }),
  );
  files.set(
    "/mod.ts",
    `export { add } from "./add.ts";\nexport type { Pair } from "./types.ts";\n`,
  );
  files.set(
    "/add.ts",
    `import type { Pair } from "./types.ts";\n\n/** Adds both values of a pair. */\nexport function add(pair: Pair): number {\n  return pair[0] + pair[1];\n}\n`,
  );
  files.set(
    "/types.ts",
    `/** Two numbers. */\nexport type Pair = [number, number];\n`,
  );
  files.set("/README.md", "# small\n\nA tiny package.\n");
  return files;
}

function wideTs(scope: string, modules = 1500, groups = 50): Files {
  const files: Files = new Map();
  const exports: Record<string, string> = { ".": "./mod.ts" };
  const perGroup = Math.ceil(modules / groups);
  for (let i = 0; i < modules; i++) {
    const prev = i > 0 ? i - 1 : null;
    const lines: string[] = [];
    if (prev !== null) {
      lines.push(
        `import { area${prev}, type Shape${prev} } from "./m${prev}.ts";`,
        "",
      );
    }
    lines.push(
      `/**`,
      ` * A shape with an identifier, used by {@linkcode area${i}}.`,
      ` *`,
      ` * @example Usage`,
      ` * \`\`\`ts`,
      ` * const s: Shape${i} = { id: ${i}, name: "s${i}", tags: [] };`,
      ` * area${i}(s);`,
      ` * \`\`\``,
      ` */`,
      `export interface Shape${i} {`,
      `  /** The identifier. */`,
      `  id: number;`,
      `  /** The display name. */`,
      `  name: string;`,
      `  /** Free-form tags. */`,
      `  tags: readonly string[];`,
      prev !== null ? `  /** The next shape. */\n  next?: Shape${prev};` : "",
      `}`,
      ``,
      `/**`,
      ` * Computes the area of a shape.`,
      ` *`,
      ` * @param shape The shape to measure.`,
      ` * @returns The area.`,
      ` */`,
      `export function area${i}(shape: Shape${i}): number {`,
      prev !== null
        ? `  return shape.id * ${
          i + 1
        } + (shape.next ? area${prev}(shape.next) : 0);`
        : `  return shape.id;`,
      `}`,
      ``,
      `/** A typed store of shapes. */`,
      `export class Store${i}<T extends Shape${i}> {`,
      `  #items: T[] = [];`,
      ``,
      `  /** Adds an item. */`,
      `  add(item: T): this {`,
      `    this.#items.push(item);`,
      `    return this;`,
      `  }`,
      ``,
      `  /** The number of items. */`,
      `  get size(): number {`,
      `    return this.#items.length;`,
      `  }`,
      ``,
      `  /** Finds an item by name. */`,
      `  find(name: string): T | undefined {`,
      `    return this.#items.find((item) => item.name === name);`,
      `  }`,
      `}`,
      ``,
      `/** The keys of {@linkcode Shape${i}}. */`,
      `export type Key${i} = keyof Shape${i} | \`k\${number}\`;`,
      ``,
      `/** The default shape. */`,
      `export const DEFAULT_${i}: Shape${i} = { id: ${i}, name: "s${i}", tags: [] };`,
      ``,
    );
    files.set(`/m${i}.ts`, lines.join("\n"));
  }
  const mod: string[] = [];
  for (let g = 0; g < groups; g++) {
    const body: string[] = [];
    for (let i = g * perGroup; i < Math.min(modules, (g + 1) * perGroup); i++) {
      body.push(`export * from "./m${i}.ts";`);
    }
    files.set(`/g${g}.ts`, body.join("\n") + "\n");
    exports[`./g${g}`] = `./g${g}.ts`;
    mod.push(`export * from "./g${g}.ts";`);
  }
  files.set("/mod.ts", `/** @module */\n${mod.join("\n")}\n`);
  files.set("/jsr.json", config(scope, `${PACKAGE_PREFIX}wide-ts`, exports));
  return files;
}

function selfTypedJs(scope: string, modules = 1500, groups = 15): Files {
  const files: Files = new Map();
  const exports: Record<string, string> = {};
  const perGroup = Math.ceil(modules / groups);
  for (let i = 0; i < modules; i++) {
    const prev = i > 0 ? i - 1 : null;
    const cases: string[] = [];
    for (let c = 0; c < 40; c++) {
      cases.push(
        `    case ${c}:\n      total += input.charCodeAt(${c} % input.length) * ${
          c + i
        };\n      break;`,
      );
    }
    files.set(
      `/dist/f${i}.js`,
      [
        `// @ts-self-types="./f${i}.d.ts"`,
        prev !== null ? `import { run${prev} } from "./f${prev}.js";` : "",
        ``,
        `export function run${i}(input) {`,
        `  let total = 0;`,
        `  for (let n = 0; n < input.length; n++) {`,
        `    switch (n % 40) {`,
        ...cases,
        `    }`,
        `  }`,
        prev !== null
          ? `  return total + run${prev}(input.slice(1));`
          : `  return total;`,
        `}`,
        ``,
        `export class Widget${i} {`,
        `  constructor(opts) {`,
        `    this.size = opts.size;`,
        `  }`,
        `  render() {`,
        `    return "<w${i}>" + "x".repeat(this.size) + "</w${i}>";`,
        `  }`,
        `}`,
        ``,
      ].join("\n"),
    );
    files.set(
      `/dist/f${i}.d.ts`,
      [
        `/** Runs step ${i}. */`,
        `export declare function run${i}(input: string): number;`,
        `/** Widget number ${i}. */`,
        `export declare class Widget${i} {`,
        `  constructor(opts: { size: number });`,
        `  size: number;`,
        `  render(): string;`,
        `}`,
        ``,
      ].join("\n"),
    );
  }
  for (let g = 0; g < groups; g++) {
    const js: string[] = [`// @ts-self-types="./index.d.ts"`];
    const dts: string[] = [];
    for (let i = g * perGroup; i < Math.min(modules, (g + 1) * perGroup); i++) {
      js.push(`export * from "../f${i}.js";`);
      dts.push(`export * from "../f${i}.d.ts";`);
    }
    files.set(`/dist/g${g}/index.js`, js.join("\n") + "\n");
    files.set(`/dist/g${g}/index.d.ts`, dts.join("\n") + "\n");
    exports[g === 0 ? "." : `./g${g}`] = `./dist/g${g}/index.js`;
  }
  files.set(
    "/jsr.json",
    config(scope, `${PACKAGE_PREFIX}self-typed-js`, exports),
  );
  return files;
}

function dep(scope: string): Files {
  const files: Files = new Map();
  const exports: Record<string, string> = { ".": "./mod.ts" };
  for (let i = 0; i < DEP_EXPORTS; i++) {
    files.set(
      `/s${i}.ts`,
      `/** Returns ${i}. */\nexport function s${i}(): number {\n  return ${i};\n}\n`,
    );
    exports[`./s${i}`] = `./s${i}.ts`;
  }
  files.set("/mod.ts", `export { s0 } from "./s0.ts";\n`);
  files.set("/jsr.json", config(scope, DEP_PACKAGE, exports));
  return files;
}

function manyDeps(scope: string): Files {
  const files: Files = new Map();
  const mod: string[] = [];
  for (let i = 0; i < DEP_EXPORTS; i++) {
    files.set(
      `/u${i}.ts`,
      `import { s${i} } from "jsr:@${scope}/${DEP_PACKAGE}@^1.0.0/s${i}";\n\n/** Uses s${i}. */\nexport function u${i}(): number {\n  return s${i}() + ${i};\n}\n`,
    );
    mod.push(`export * from "./u${i}.ts";`);
  }
  files.set("/mod.ts", mod.join("\n") + "\n");
  files.set(
    "/jsr.json",
    config(scope, `${PACKAGE_PREFIX}many-deps`, { ".": "./mod.ts" }),
  );
  return files;
}

const CODE_EXT = /\.(m|c)?[jt]sx?$/;
const JSR_SPECIFIER = /jsr:\/?@([a-z0-9_-]+)\/([a-z0-9_-]+)(@[^/"'`\s]*)?/g;

function rewriteJsr(text: string): string {
  return text.replace(
    JSR_SPECIFIER,
    (_, scope, name, range = "") =>
      `npm:@jsr-perf/${scope}__${name}${range.includes("*") ? "" : range}`,
  );
}

async function fetchRetry(
  url: string,
  init: RequestInit = {},
): Promise<Response> {
  for (let attempt = 1;; attempt++) {
    try {
      const res = await fetch(url, {
        ...init,
        signal: AbortSignal.timeout(60_000),
      });
      if (res.ok || attempt === 3) return res;
      await res.body?.cancel();
    } catch (e) {
      if (attempt === 3) throw e;
    }
  }
}

async function fetchReal(
  scope: string,
  pkg: (typeof REAL_PACKAGES)[number],
): Promise<Files> {
  const cache = join(PERF_DIR, "cache", pkg.source, pkg.version);
  const metaPath = join(cache, "meta.json");
  let meta: {
    manifest: Record<string, { checksum: string }>;
    exports: Record<string, string>;
  };
  try {
    meta = JSON.parse(await Deno.readTextFile(metaPath));
  } catch {
    const res = await fetchRetry(
      `https://jsr.io/${pkg.source}/${pkg.version}_meta.json`,
    );
    if (!res.ok) throw new Error(`fetching ${pkg.source} meta: ${res.status}`);
    meta = await res.json();
    await Deno.mkdir(cache, { recursive: true });
    await Deno.writeTextFile(metaPath, JSON.stringify(meta));
  }

  const paths = Object.keys(meta.manifest).sort();
  const files: Files = new Map();
  let next = 0;
  const worker = async () => {
    while (next < paths.length) {
      const path = paths[next++];
      const local = join(cache, "files", path);
      let data: Uint8Array<ArrayBuffer>;
      try {
        data = await Deno.readFile(local);
      } catch {
        const res = await fetchRetry(
          `https://jsr.io/${pkg.source}/${pkg.version}${path}`,
          { headers: { accept: "*/*" } },
        );
        if (!res.ok) throw new Error(`fetching ${path}: ${res.status}`);
        data = new Uint8Array(await res.arrayBuffer());
        const sum = "sha256-" +
          encodeHex(await crypto.subtle.digest("SHA-256", data));
        if (sum !== meta.manifest[path].checksum) {
          throw new Error(`checksum mismatch for ${pkg.source}${path}`);
        }
        await Deno.mkdir(dirname(local), { recursive: true });
        await Deno.writeFile(local, data);
      }
      files.set(path, data);
    }
  };
  await Promise.all(Array.from({ length: 32 }, worker));

  let imports: Record<string, string> | undefined;
  for (const name of ["/deno.json", "/deno.jsonc", "/jsr.json", "/jsr.jsonc"]) {
    const data = files.get(name);
    if (!data) continue;
    files.delete(name);
    if (name.endsWith(".json")) {
      const parsed = JSON.parse(new TextDecoder().decode(data as Uint8Array));
      if (parsed.imports && !imports) imports = parsed.imports;
    }
  }
  const decoder = new TextDecoder();
  for (const [path, data] of files) {
    if (CODE_EXT.test(path)) {
      files.set(path, rewriteJsr(decoder.decode(data as Uint8Array)));
    }
  }
  const extra: Record<string, unknown> = {};
  if (imports) {
    extra.imports = Object.fromEntries(
      Object.entries(imports).map(([k, v]) => [k, rewriteJsr(v)]),
    );
  }
  files.set(
    "/jsr.json",
    config(scope, `${PACKAGE_PREFIX}${pkg.name}`, meta.exports, extra),
  );
  return files;
}

async function writeTarball(path: string, files: Files) {
  const encoder = new TextEncoder();
  const entries: TarStreamInput[] = [...files.keys()].sort().map((p) => {
    const value = files.get(p)!;
    const data = typeof value === "string" ? encoder.encode(value) : value;
    return {
      type: "file",
      path: p.slice(1),
      size: data.byteLength,
      readable: ReadableStream.from([data]),
      options: { mtime: 0 },
    };
  });
  await Deno.mkdir(dirname(path), { recursive: true });
  const file = await Deno.open(path, {
    write: true,
    create: true,
    truncate: true,
  });
  await ReadableStream.from(entries)
    .pipeThrough(new TarStream())
    .pipeThrough(new CompressionStream("gzip"))
    .pipeTo(file.writable);
}

function stats(files: Files): { inputFiles: number; inputBytes: number } {
  let inputBytes = 0;
  for (const v of files.values()) {
    inputBytes += typeof v === "string"
      ? new TextEncoder().encode(v).byteLength
      : v.byteLength;
  }
  return { inputFiles: files.size, inputBytes };
}

export async function buildCorpus(
  scope: string,
  options: { only?: string[]; real?: boolean } = {},
): Promise<{ dir: string; manifest: CorpusManifest }> {
  const dir = join(PERF_DIR, "corpus", scope);
  const want = (name: string) =>
    !options.only?.length || options.only.includes(name);

  const builders: [string, () => Promise<Files> | Files, string?][] = [
    ["small", () => small(scope)],
    ["wide-ts", () => wideTs(scope)],
    ["self-typed-js", () => selfTypedJs(scope)],
    ["many-deps", () => manyDeps(scope)],
  ];
  if (options.real !== false) {
    for (const pkg of REAL_PACKAGES) {
      builders.push([
        pkg.name,
        () => fetchReal(scope, pkg),
        `${pkg.source}@${pkg.version}`,
      ]);
    }
  }

  const manifest: CorpusManifest = { scope, cases: [], seeds: [] };
  for (const [name, build, source] of builders) {
    if (!want(name)) continue;
    const files = await build();
    const file = `${name}.tgz`;
    await writeTarball(join(dir, file), files);
    manifest.cases.push({
      name,
      package: `${PACKAGE_PREFIX}${name}`,
      file,
      configFile: "/jsr.json",
      ...stats(files),
      ...(source ? { source } : {}),
    });
  }

  if (manifest.cases.some((c) => c.name === "many-deps")) {
    await writeTarball(join(dir, "dep.tgz"), dep(scope));
    manifest.seeds.push({
      package: DEP_PACKAGE,
      file: "dep.tgz",
      configFile: "/jsr.json",
      versions: Array.from({ length: DEP_VERSIONS }, (_, i) => `1.0.${i}`),
    });
  }

  await Deno.writeTextFile(
    join(dir, "manifest.json"),
    JSON.stringify(manifest, null, 2) + "\n",
  );
  return { dir, manifest };
}

if (import.meta.main) {
  const scope = Deno.args[0] ?? "foo";
  const { dir, manifest } = await buildCorpus(scope);
  for (const c of manifest.cases) {
    console.log(`${c.name}: ${c.inputFiles} files, ${c.inputBytes} bytes`);
  }
  console.log(`wrote ${dir}`);
}
