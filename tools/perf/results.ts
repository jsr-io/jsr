// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { dirname, fromFileUrl, join } from "@std/path";

export const REPO_ROOT = join(dirname(fromFileUrl(import.meta.url)), "../..");
export const PERF_DIR = join(REPO_ROOT, "target/perf");

export interface CaseResult {
  status: "success" | "failure" | "error" | "timeout";
  errorCode?: string;
  errorMessage?: string;
  inputFiles: number;
  inputBytes: number;
  peakBytes?: number;
  durationMs?: number;
  latencyMs?: number;
  cpuMs?: number;
  wallMs?: number;
  invocations?: number;
  outcomes?: string[];
  spansMs?: Record<string, number>;
  outputFiles?: number;
  npmSize?: number;
  npmHash?: string;
}

export interface RunResult {
  schema: 1;
  mode: "staging" | "native";
  label?: string;
  gitSha?: string;
  startedAt: string;
  target?: string;
  version?: string;
  cases: Record<string, CaseResult>;
}

export async function gitSha(): Promise<string | undefined> {
  try {
    const out = await new Deno.Command("git", {
      args: ["rev-parse", "--short", "HEAD"],
      cwd: REPO_ROOT,
      stdout: "piped",
      stderr: "null",
    }).output();
    return out.success
      ? new TextDecoder().decode(out.stdout).trim()
      : undefined;
  } catch {
    return undefined;
  }
}

export async function writeResult(
  result: RunResult,
  out: string | undefined,
): Promise<string> {
  const path = out ??
    join(
      PERF_DIR,
      "results",
      `${result.mode}-${result.startedAt.replace(/[:.]/g, "-")}.json`,
    );
  await Deno.mkdir(dirname(path), { recursive: true });
  await Deno.writeTextFile(path, JSON.stringify(result, null, 2) + "\n");
  return path;
}

export function formatBytes(n: number | undefined): string {
  if (n === undefined) return "-";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function printSummary(result: RunResult) {
  const rows = Object.entries(result.cases).map(([name, c]) => ({
    case: name,
    status: c.errorCode ? `${c.status} (${c.errorCode})` : c.status,
    files: c.inputFiles,
    peak: formatBytes(c.peakBytes),
    durationMs: c.durationMs ?? "-",
    cpuMs: c.cpuMs ?? "-",
    wallMs: c.wallMs ?? "-",
    latencyMs: c.latencyMs ?? "-",
    npm: formatBytes(c.npmSize),
  }));
  console.table(rows);
}
