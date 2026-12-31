// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { parseArgs } from "@std/cli/parse-args";
import { join } from "@std/path";
import { buildCorpus } from "./corpus.ts";
import {
  type CaseResult,
  gitSha,
  PERF_DIR,
  printSummary,
  REPO_ROOT,
  type RunResult,
  writeResult,
} from "./results.ts";

const args = parseArgs(Deno.args, {
  string: ["only", "out", "label"],
  boolean: ["no-real", "debug"],
});

const only = args.only?.split(",").filter(Boolean);
const { dir } = await buildCorpus("foo", { only, real: !args["no-real"] });

const raw = join(PERF_DIR, "native-raw.json");
const startedAt = new Date();
const cargo = await new Deno.Command("cargo", {
  args: [
    "test",
    "-p",
    "registry_api_tasks",
    ...(args.debug ? [] : ["--release"]),
    "--",
    "--ignored",
    "--exact",
    "perf::perf_native",
    "--nocapture",
    "--test-threads=1",
  ],
  cwd: REPO_ROOT,
  env: { JSR_PERF_CORPUS: dir, JSR_PERF_OUT: raw },
  stdout: "inherit",
  stderr: "inherit",
}).output();
if (!cargo.success) Deno.exit(cargo.code || 1);

const result: RunResult = {
  schema: 1,
  mode: "native",
  label: args.label,
  gitSha: await gitSha(),
  startedAt: startedAt.toISOString(),
  cases: JSON.parse(await Deno.readTextFile(raw)) as Record<string, CaseResult>,
};

printSummary(result);
console.log(`wrote ${await writeResult(result, args.out)}`);
