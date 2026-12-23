// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { parseArgs } from "@std/cli/parse-args";
import { type CaseResult, formatBytes, type RunResult } from "./results.ts";

const args = parseArgs(Deno.args, {
  string: ["threshold"],
  boolean: ["fail-on-regression"],
});

const [basePath, headPath] = args._.map(String);
if (!basePath || !headPath) {
  console.error(
    "usage: deno task perf:compare <base.json> <head.json> [--threshold <percent>] [--fail-on-regression]",
  );
  Deno.exit(2);
}

const override = args.threshold === undefined
  ? undefined
  : Number(args.threshold);
const base: RunResult = JSON.parse(await Deno.readTextFile(basePath));
const head: RunResult = JSON.parse(await Deno.readTextFile(headPath));

type Metric = {
  key: keyof CaseResult;
  label: string;
  format: (v: number) => string;
  threshold: number;
  noise: number;
};

const ms = (v: number) => `${v} ms`;

const METRICS: Metric[] = [
  {
    key: "peakBytes",
    label: "peak memory",
    format: formatBytes,
    threshold: 5,
    noise: 512 * 1024,
  },
  { key: "cpuMs", label: "CPU", format: ms, threshold: 15, noise: 20 },
  {
    key: "durationMs",
    label: "duration",
    format: ms,
    threshold: 25,
    noise: 50,
  },
  { key: "wallMs", label: "wall", format: ms, threshold: 50, noise: 200 },
  {
    key: "latencyMs",
    label: "latency",
    format: ms,
    threshold: 50,
    noise: 1000,
  },
  {
    key: "npmSize",
    label: "npm size",
    format: formatBytes,
    threshold: 1,
    noise: 256,
  },
];

function statusText(c: CaseResult | undefined): string {
  if (!c) return "missing";
  return c.errorCode ? `${c.status} (${c.errorCode})` : c.status;
}

const lines: string[] = [];
let regressions = 0;
let improvements = 0;

lines.push(
  `### Perf: ${base.mode} ${base.gitSha ?? "?"}${
    base.label ? ` (${base.label})` : ""
  } → ${head.mode} ${head.gitSha ?? "?"}${
    head.label ? ` (${head.label})` : ""
  }`,
  "",
);
if (base.mode !== head.mode) {
  lines.push(
    `> Comparing a ${base.mode} run with a ${head.mode} run; only shared metrics are meaningful.`,
    "",
  );
}
lines.push("| case | metric | base | head | change |", "|---|---|---|---|---|");

const names = [
  ...new Set([...Object.keys(base.cases), ...Object.keys(head.cases)]),
];
for (const name of names) {
  const a = base.cases[name];
  const b = head.cases[name];
  const sa = statusText(a);
  const sb = statusText(b);
  if (!a || !b) {
    lines.push(
      `| ${name} | status | ${sa} | ${sb} | ${a ? "removed" : "new"} |`,
    );
    continue;
  }
  if (sa !== sb) {
    const bad = b.status !== "success";
    if (bad) regressions++;
    else improvements++;
    lines.push(`| ${name} | status | ${sa} | ${sb} | ${bad ? "🔴" : "🟢"} |`);
  }
  for (const m of METRICS) {
    const va = a[m.key] as number | undefined;
    const vb = b[m.key] as number | undefined;
    if (va === undefined || vb === undefined) continue;
    const diff = vb - va;
    const pct = va === 0 ? (vb === 0 ? 0 : Infinity) : (diff / va) * 100;
    let mark = "";
    if (
      Math.abs(diff) > m.noise && Math.abs(pct) >= (override ?? m.threshold)
    ) {
      if (m.key === "npmSize") {
        mark = "⚪";
      } else if (diff > 0) {
        mark = "🔴";
        regressions++;
      } else {
        mark = "🟢";
        improvements++;
      }
    }
    const change = `${diff >= 0 ? "+" : ""}${
      Number.isFinite(pct) ? pct.toFixed(1) : "∞"
    }% ${mark}`
      .trim();
    lines.push(
      `| ${name} | ${m.label} | ${m.format(va)} | ${
        m.format(vb)
      } | ${change} |`,
    );
  }
  if (a.npmHash && b.npmHash && a.npmHash !== b.npmHash) {
    lines.push(
      `| ${name} | npm output | ${a.npmHash} | ${b.npmHash} | changed ⚪ |`,
    );
  }
  if (
    a.outputFiles !== undefined && b.outputFiles !== undefined &&
    a.outputFiles !== b.outputFiles
  ) {
    lines.push(
      `| ${name} | output files | ${a.outputFiles} | ${b.outputFiles} | changed ⚪ |`,
    );
  }
}

lines.push(
  "",
  `${regressions} regression(s), ${improvements} improvement(s). Thresholds: ${
    override === undefined
      ? METRICS.map((m) => `${m.label} ${m.threshold}%`).join(", ")
      : `${override}%`
  }. ⚪ marks output changes, which may be intended.`,
);
console.log(lines.join("\n"));

if (args["fail-on-regression"] && regressions > 0) Deno.exit(1);
