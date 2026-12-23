# Publish perf harness

Publishes a fixed corpus of packages and records how expensive each publish was,
so changes to the publish pipeline can be compared against each other.

The corpus is built by `corpus.ts` into `target/perf/corpus/<scope>`. It has
generated packages (`small`, `wide-ts`, `self-typed-js`, and `many-deps`, which
imports 300 subpaths of a dependency with 150 versions) plus pinned real
packages from jsr.io with their `jsr:` dependencies rewritten to `npm:`
placeholders, so they publish anywhere.

`deno task perf:native` runs the corpus through the real publish task against
the local test database and fake S3, with a counting allocator. It gives exact
peak heap and duration, natively rather than in wasm, so use it for relative
comparisons. It needs the same Postgres as `cargo test`.

`deno task perf:staging` publishes the corpus to staging as
`@foo/cli-e2e-perf-*` with a fresh prerelease version and waits for each task.
It needs `JSR_PERF_TOKEN`. With `CLOUDFLARE_API_TOKEN` (Workers observability
read) it also pulls CPU time, wall time and outcome for each publish from
Workers Logs; an `exceededMemory` outcome shows up there. Staging can't report
memory per publish without changes to the worker.

Both take `--only a,b`, `--no-real`, `--label` and `--out`. Results go to
`target/perf/results` by default. Compare any two runs with
`deno task perf:compare base.json head.json`.

CI runs the staging harness after each staging deploy, uploads the results and
puts a comparison with the last merge queue run in the job summary. On PRs with
the `test-on-staging` label it also keeps one comment on the PR up to date with
that comparison. It never fails the job.
