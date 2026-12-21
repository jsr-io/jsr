// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { parseArgs } from "@std/cli/parse-args";
import { join } from "@std/path";
import { encodeHex } from "@std/encoding/hex";
import { UntarStream } from "@std/tar/untar-stream";
import { buildCorpus, type CorpusCase } from "./corpus.ts";
import {
  type CaseResult,
  gitSha,
  printSummary,
  type RunResult,
  writeResult,
} from "./results.ts";

const args = parseArgs(Deno.args, {
  string: ["only", "out", "label", "scope", "version", "worker"],
  boolean: ["no-real", "no-cf"],
  default: { scope: "foo", worker: "deno-registry3-staging-jsr-api-tasks" },
});

const JSR_URL =
  (Deno.env.get("JSR_URL") ?? "https://deno-registry-staging.net/")
    .replace(/\/?$/, "/");
const JSR_API_URL =
  (Deno.env.get("JSR_API_URL") ?? "https://api.deno-registry-staging.net/")
    .replace(/\/?$/, "/");
const JSR_NPM_URL = (Deno.env.get("JSR_NPM_URL") ??
  `https://npm.${new URL(JSR_URL).host}/`).replace(/\/?$/, "/");
const TOKEN = Deno.env.get("JSR_PERF_TOKEN");
const BYPASS = Deno.env.get("JSR_E2E_BYPASS_TOKEN");
const CF_TOKEN = Deno.env.get("CLOUDFLARE_API_TOKEN");
const CF_ACCOUNT = Deno.env.get("CLOUDFLARE_ACCOUNT_ID") ??
  "c3f1be9953433bc0c6fcf7df942a5fea";

const TASK_TIMEOUT_MS = 15 * 60 * 1000;
const SEED_CONCURRENCY = 8;

if (!TOKEN) {
  console.log("JSR_PERF_TOKEN is not set, skipping the staging perf run");
  Deno.exit(0);
}

function api(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  headers.set("authorization", `Bearer ${TOKEN}`);
  if (BYPASS) headers.set("x-jsr-e2e", BYPASS);
  return fetch(new URL(path, JSR_API_URL), { ...init, headers });
}

function get(url: string, accept = "application/json"): Promise<Response> {
  const headers = new Headers({ accept });
  if (BYPASS) headers.set("x-jsr-e2e", BYPASS);
  return fetch(url, { headers });
}

interface Task {
  id: string;
  status: string;
  error?: { code: string; message: string } | null;
  createdAt: string;
  updatedAt: string;
}

async function ensurePackage(scope: string, name: string) {
  const res = await api(`scopes/${scope}/packages`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ package: name }),
  });
  await res.body?.cancel();
  if (!res.ok && res.status !== 409) {
    throw new Error(`creating @${scope}/${name}: ${res.status}`);
  }
}

async function submit(
  scope: string,
  name: string,
  version: string,
  tarball: Uint8Array<ArrayBuffer>,
  configFile: string,
): Promise<Task> {
  const res = await api(
    `scopes/${scope}/packages/${name}/versions/${version}?config=${configFile}`,
    {
      method: "POST",
      headers: {
        "content-type": "application/x-tar",
        "content-encoding": "gzip",
      },
      body: tarball,
    },
  );
  const body = await res.text();
  if (!res.ok) {
    throw new Error(
      `publishing @${scope}/${name}@${version}: ${res.status} ${body}`,
    );
  }
  return JSON.parse(body);
}

async function waitForTask(id: string): Promise<Task | undefined> {
  const deadline = Date.now() + TASK_TIMEOUT_MS;
  while (Date.now() < deadline) {
    const res = await api(`publishing_tasks/${id}`);
    if (res.ok) {
      const task: Task = await res.json();
      if (task.status === "success" || task.status === "failure") return task;
    } else {
      await res.body?.cancel();
    }
    await new Promise((r) => setTimeout(r, 3000));
  }
  return undefined;
}

async function seed(
  scope: string,
  dir: string,
  s: { package: string; file: string; configFile: string; versions: string[] },
) {
  await ensurePackage(scope, s.package);
  const existing = new Set<string>();
  const res = await get(`${JSR_URL}@${scope}/${s.package}/meta.json`);
  if (res.ok) {
    for (const v of Object.keys((await res.json()).versions ?? {})) {
      existing.add(v);
    }
  } else {
    await res.body?.cancel();
  }
  const missing = s.versions.filter((v) => !existing.has(v));
  if (!missing.length) return;
  console.log(`seeding ${missing.length} versions of @${scope}/${s.package}`);
  const tarball = await Deno.readFile(join(dir, s.file));
  let next = 0;
  const worker = async () => {
    while (next < missing.length) {
      const version = missing[next++];
      const task = await submit(
        scope,
        s.package,
        version,
        tarball,
        s.configFile,
      ).catch((e) => {
        if (String(e).includes(": 409 ")) return undefined;
        throw e;
      });
      if (!task) continue;
      const done = await waitForTask(task.id);
      if (done?.status !== "success") {
        throw new Error(
          `seeding @${scope}/${s.package}@${version}: ${JSON.stringify(done)}`,
        );
      }
    }
  };
  await Promise.all(Array.from({ length: SEED_CONCURRENCY }, worker));
}

async function npmFingerprint(
  scope: string,
  name: string,
  version: string,
): Promise<{ npmSize?: number; npmHash?: string }> {
  let tarballUrl: string | undefined;
  for (let attempt = 0; attempt < 6 && !tarballUrl; attempt++) {
    if (attempt) await new Promise((r) => setTimeout(r, 5000));
    const res = await get(`${JSR_NPM_URL}@jsr/${scope}__${name}`);
    if (!res.ok) {
      await res.body?.cancel();
      continue;
    }
    tarballUrl = (await res.json()).versions?.[version]?.dist?.tarball;
  }
  if (!tarballUrl) return {};
  const tgz = await get(tarballUrl, "*/*");
  if (!tgz.ok || !tgz.body) return {};
  const bytes = new Uint8Array(await tgz.arrayBuffer());
  const entries: [string, string][] = [];
  const decoder = new TextDecoder();
  for await (
    const entry of ReadableStream.from([bytes])
      .pipeThrough(new DecompressionStream("gzip"))
      .pipeThrough(new UntarStream())
  ) {
    if (!entry.readable) continue;
    const content = decoder.decode(
      new Uint8Array(await new Response(entry.readable).arrayBuffer()),
    ).replaceAll(version, "<version>");
    const digest = await crypto.subtle.digest(
      "SHA-256",
      new TextEncoder().encode(content),
    );
    entries.push([entry.path, encodeHex(digest)]);
  }
  entries.sort(([a], [b]) => a.localeCompare(b));
  const digest = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(entries.map((e) => e.join(" ")).join("\n")),
  );
  return { npmSize: bytes.byteLength, npmHash: encodeHex(digest).slice(0, 16) };
}

async function outputFiles(
  scope: string,
  name: string,
  version: string,
): Promise<number | undefined> {
  const res = await get(`${JSR_URL}@${scope}/${name}/${version}_meta.json`);
  if (!res.ok) {
    await res.body?.cancel();
    return undefined;
  }
  const meta = await res.json();
  return Object.keys(meta.manifest ?? {}).length;
}

async function runCase(
  scope: string,
  dir: string,
  c: CorpusCase,
  version: string,
): Promise<{ result: CaseResult; taskId?: string; from: number }> {
  const from = Date.now();
  const base: CaseResult = {
    status: "error",
    inputFiles: c.inputFiles,
    inputBytes: c.inputBytes,
  };
  try {
    await ensurePackage(scope, c.package);
    const tarball = await Deno.readFile(join(dir, c.file));
    const task = await submit(scope, c.package, version, tarball, c.configFile);
    const done = await waitForTask(task.id);
    if (!done) {
      return { result: { ...base, status: "timeout" }, taskId: task.id, from };
    }
    const result: CaseResult = {
      ...base,
      status: done.status as CaseResult["status"],
      latencyMs: Date.parse(done.updatedAt) - Date.parse(done.createdAt),
    };
    if (done.error) {
      result.errorCode = done.error.code;
      result.errorMessage = done.error.message;
    }
    if (done.status === "success") {
      result.outputFiles = await outputFiles(scope, c.package, version);
      Object.assign(result, await npmFingerprint(scope, c.package, version));
    }
    return { result, taskId: task.id, from };
  } catch (e) {
    return {
      result: {
        ...base,
        errorMessage: e instanceof Error ? e.message : String(e),
      },
      from,
    };
  }
}

interface CfEvent {
  timestamp: number;
  $metadata: { traceId?: string; type?: string };
  $workers?: { cpuTimeMs?: number; wallTimeMs?: number; outcome?: string };
  source?: { name?: string; durationMS?: number };
}

async function cfQuery(
  from: number,
  filters: unknown[],
  limit = 500,
): Promise<CfEvent[]> {
  const res = await fetch(
    `https://api.cloudflare.com/client/v4/accounts/${CF_ACCOUNT}/workers/observability/telemetry/query`,
    {
      method: "POST",
      headers: {
        authorization: `Bearer ${CF_TOKEN}`,
        "content-type": "application/json",
      },
      body: JSON.stringify({
        queryId: "adhoc",
        timeframe: { from, to: Date.now() },
        view: "events",
        limit,
        parameters: { filters },
      }),
    },
  );
  if (!res.ok) {
    throw new Error(`observability query: ${res.status} ${await res.text()}`);
  }
  const body = await res.json();
  return body.result?.events?.events ?? [];
}

async function cfMetrics(
  worker: string,
  taskId: string,
  from: number,
): Promise<Partial<CaseResult> | undefined> {
  const service = {
    key: "$metadata.service",
    operation: "eq",
    type: "string",
    value: worker,
  };
  const tagged = await cfQuery(from, [service, {
    key: "publish_id",
    operation: "eq",
    type: "string",
    value: taskId,
  }]);
  const traces = [
    ...new Set(tagged.map((e) => e.$metadata.traceId).filter(Boolean)),
  ] as string[];
  if (!traces.length) return undefined;

  let cpuMs = 0;
  let wallMs = 0;
  let invocations = 0;
  const outcomes: string[] = [];
  const spansMs: Record<string, number> = {};
  for (const traceId of traces) {
    const events = await cfQuery(from, [service, {
      key: "$metadata.traceId",
      operation: "eq",
      type: "string",
      value: traceId,
    }], 2000);
    for (const e of events) {
      if (e.$metadata.type === "cf-worker-event" && e.$workers) {
        invocations++;
        cpuMs += e.$workers.cpuTimeMs ?? 0;
        wallMs += e.$workers.wallTimeMs ?? 0;
        if (e.$workers.outcome) outcomes.push(e.$workers.outcome);
      } else if (e.source?.name && typeof e.source.durationMS === "number") {
        spansMs[e.source.name] = (spansMs[e.source.name] ?? 0) +
          e.source.durationMS;
      }
    }
  }
  if (!invocations) return undefined;
  return { cpuMs, wallMs, invocations, outcomes, spansMs };
}

const only = args.only?.split(",").filter(Boolean);
const scope = args.scope;
const { dir, manifest } = await buildCorpus(scope, {
  only,
  real: !args["no-real"],
});

for (const s of manifest.seeds) await seed(scope, dir, s);

const startedAt = new Date();
const version = args.version ??
  `0.0.0-perf.${startedAt.toISOString().replace(/\D/g, "").slice(0, 14)}`;
const result: RunResult = {
  schema: 1,
  mode: "staging",
  label: args.label,
  gitSha: await gitSha(),
  startedAt: startedAt.toISOString(),
  target: JSR_API_URL,
  version,
  cases: {},
};

const tasks: { name: string; taskId: string; from: number }[] = [];
for (const c of manifest.cases) {
  console.log(`publishing ${c.name} (${c.inputFiles} files)`);
  const { result: r, taskId, from } = await runCase(scope, dir, c, version);
  result.cases[c.name] = r;
  if (taskId) tasks.push({ name: c.name, taskId, from });
  console.log(`  ${r.status}${r.errorCode ? ` ${r.errorCode}` : ""}`);
}

if (CF_TOKEN && !args["no-cf"]) {
  console.log("waiting for Workers observability data");
  const pending = new Map(tasks.map((t) => [t.name, t]));
  const deadline = Date.now() + 5 * 60 * 1000;
  while (pending.size && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 20000));
    for (const [name, t] of pending) {
      try {
        const m = await cfMetrics(args.worker, t.taskId, t.from - 60000);
        if (m) {
          Object.assign(result.cases[name], m);
          pending.delete(name);
        }
      } catch (e) {
        console.warn(`  ${name}: ${e instanceof Error ? e.message : e}`);
      }
    }
  }
  for (const name of pending.keys()) {
    console.warn(`  no observability data for ${name}`);
  }
} else {
  console.log(
    "CLOUDFLARE_API_TOKEN is not set, skipping CPU metrics",
  );
}

printSummary(result);
console.log(`wrote ${await writeResult(result, args.out)}`);
