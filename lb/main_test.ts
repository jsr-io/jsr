// Copyright 2024 the JSR authors. All rights reserved. MIT license.

import { assertEquals } from "@std/assert";
import {
  isDocsDiffSourceRoute,
  isModuleFilePath,
  isStaticAssetPath,
  route,
} from "./main.ts";
import type { PartialBucket, WorkerEnv } from "./types.ts";

Deno.test("isDocsDiffSourceRoute matches doc pages", () => {
  for (
    const path of [
      "/@scope/pkg/doc",
      "/@scope/pkg/doc/",
      "/@scope/pkg/doc/all_symbols",
      "/@scope/pkg/doc/~/Foo",
      "/@scope/pkg/doc/mod.ts/~/Foo.bar",
      "/@scope/pkg@1.2.3/doc",
      "/@scope/pkg@1.2.3/doc/~/Foo",
    ]
  ) {
    assertEquals(isDocsDiffSourceRoute(path), true, path);
  }
});

Deno.test("isDocsDiffSourceRoute matches diff pages", () => {
  for (
    const path of [
      "/@scope/pkg/diff/1.0.0...2.0.0",
      "/@scope/pkg/diff/1.0.0...2.0.0/all_symbols",
      "/@scope/pkg/diff/1.0.0...2.0.0/~/Foo",
      "/@scope/pkg/diff/...2.0.0/mod.ts/~/Foo",
    ]
  ) {
    assertEquals(isDocsDiffSourceRoute(path), true, path);
  }
});

Deno.test("isDocsDiffSourceRoute matches source pages", () => {
  for (
    const path of [
      "/@scope/pkg/1.2.3",
      "/@scope/pkg/1.2.3/mod.ts",
      "/@scope/pkg/1.2.3/src/foo.ts",
      "/@scope/pkg/1.2.3-beta.1/mod.ts",
    ]
  ) {
    assertEquals(isDocsDiffSourceRoute(path), true, path);
  }
});

Deno.test("isDocsDiffSourceRoute ignores other routes", () => {
  for (
    const path of [
      "/",
      "/@scope",
      "/@scope/pkg",
      "/@scope/pkg/score",
      "/@scope/pkg/versions",
      "/@scope/pkg/dependencies",
      "/@scope/pkg/meta.json",
      "/api/scopes/scope/packages/pkg/versions/1.2.3/docs",
      "/packages",
    ]
  ) {
    assertEquals(isDocsDiffSourceRoute(path), false, path);
  }
});

// The lb keys its bucket cache entries under a reserved path prefix on the
// public origin (see BUCKET_CACHE_PREFIX). Nothing is served from there, and
// `route` must reject such requests before reaching a backend — otherwise a
// crafted request could plant a frontend response under a bucket cache key.
Deno.test("route rejects the reserved bucket-cache namespace", async () => {
  const unreachable = (what: string) => () => {
    throw new Error(`${what} must not be consulted`);
  };
  const bucket = {
    get: unreachable("bucket"),
    head: unreachable("bucket"),
  } as unknown as PartialBucket;
  const env: WorkerEnv = {
    API: { fetch: unreachable("api") } as unknown as Fetcher,
    FRONTEND: { fetch: unreachable("frontend") } as unknown as Fetcher,
    ROOT_DOMAIN: "jsr.io",
    API_DOMAIN: "api.jsr.io",
    NPM_DOMAIN: "npm.jsr.io",
    NPM_BUCKET: bucket,
    MODULES_BUCKET: bucket,
  };

  for (
    const url of [
      "https://jsr.io/__bucket-cache",
      "https://jsr.io/__bucket-cache/@scope/pkg/meta.json",
      "https://npm.jsr.io/__bucket-cache/@jsr/scope__pkg",
      "https://api.jsr.io/__bucket-cache/api/scopes/scope",
    ]
  ) {
    const res = await route(new Request(url), env);
    assertEquals(res.status, 404, url);
  }

  // A path that merely starts with the same characters is a normal route: it
  // still reaches the frontend, which this env makes throw — surfacing as the
  // proxy's 502 rather than the 404 above.
  const res = await route(
    new Request("https://jsr.io/__bucket-cache-not-really"),
    env,
  );
  assertEquals(res.status, 502);
});

Deno.test("the WAF website rules exempt the same module paths as the lb", async () => {
  const tf = await Deno.readTextFile(
    new URL("../terraform/bots.tf", import.meta.url),
  );
  const waf = new RegExp(tf.match(/module_file_path\s*=\s*"([^"]+)"/)![1]);
  for (
    const path of [
      "/@std/assert/meta.json",
      "/@std/assert/1.0.0_meta.json",
      "/@std/assert/1.0.0-beta.1_meta.json",
      "/@std/assert/1.0.0/mod.ts",
      "/@std/assert/1.0.0/src/equal.ts",
      "/@std/assert/1.0.0",
      "/@std/assert",
      "/@std/assert/doc",
      "/@std/assert/doc/~/assertEquals",
      "/@std/assert@1.0.0/doc",
      "/@std/assert/versions",
      "/@std/assert/og",
      "/@std/assert/diff/1.0.0...1.0.1",
      "/@std",
      "/packages",
    ]
  ) {
    assertEquals(waf.test(path), isModuleFilePath(path), path);
  }
});

Deno.test("isStaticAssetPath", () => {
  for (
    const path of [
      "/assets/client-entry-CTUP-jTw.js",
      "/fonts/DMSans/DMSans-Regular.woff2",
      "/images/foo.png",
      "/logos/deno.svg",
      "/favicon.ico",
      "/logo.svg",
      "/robots.txt",
    ]
  ) {
    assertEquals(isStaticAssetPath(path), true, path);
  }
  for (
    const path of [
      "/",
      "/assets",
      "/favicon.ico/x",
      "/@scope/pkg",
      "/@scope/pkg/1.0.0/assets/foo.js",
      "/packages",
      "/docs/introduction",
    ]
  ) {
    assertEquals(isStaticAssetPath(path), false, path);
  }
});

Deno.test("static assets skip the lb's auth caching", async () => {
  const env = {
    FRONTEND: {
      fetch: () =>
        Promise.resolve(
          new Response("x", {
            headers: {
              "Cache-Control": "public, max-age=31536000, immutable",
            },
          }),
        ),
    } as unknown as Fetcher,
    ROOT_DOMAIN: "jsr.io",
    API_DOMAIN: "api.jsr.io",
    NPM_DOMAIN: "npm.jsr.io",
  } as unknown as WorkerEnv;

  const res = await route(
    new Request("https://jsr.io/assets/a-123.js", {
      headers: { Cookie: "token=abc" },
    }),
    env,
  );
  assertEquals(
    res.headers.get("Cache-Control"),
    "public, max-age=31536000, immutable",
  );
  assertEquals(res.headers.get("Vary"), null);
});
