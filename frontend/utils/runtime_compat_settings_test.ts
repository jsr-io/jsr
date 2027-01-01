// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import {
  deepStrictEqual as assertEquals,
  match,
  ok as assert,
} from "node:assert/strict";
import { type ComponentProps, h } from "preact";
import { renderToString } from "preact-render-to-string";
import type { RuntimeCompat } from "./api_types.ts";

// Fresh reads deployment metadata at import time. Keep deno test permissionless.
const getEnv = Deno.env.get;
Deno.env.get = (key) => key === "DENO_DEPLOYMENT_ID" ? "test" : getEnv(key);
const { default: Settings, handler } = await import(
  "../routes/package/settings.tsx"
)
  .finally(() => {
    Deno.env.get = getEnv;
  });

const params = { scope: "scope", package: "pkg" };

function runtimeForm(runtimeCompat: RuntimeCompat) {
  const html = renderToString(h(Settings, {
    params,
    data: {
      package: {
        scope: params.scope,
        name: params.package,
        description: "",
        latestVersion: null,
        score: null,
        runtimeCompat,
        publishApproval: null,
      },
      iam: { canAdmin: true },
      downloads: { total: [], recentVersions: [] },
    },
  } as unknown as ComponentProps<typeof Settings>));

  const form = html.match(/<form\b[^>]*>[\s\S]*?<\/form>/g)?.find((form) =>
    form.includes('value="updateRuntimeCompat"')
  );
  assert(form);
  match(form, /<form\b[^>]*method="post"/i);
  match(form, /<button\b[^>]*name="action"[^>]*value="updateRuntimeCompat"/);
  const data = new FormData();
  data.set("action", "updateRuntimeCompat");
  const options = new Map<string, string>();
  for (
    const [, input, label] of form.matchAll(
      /(<input\b[^>]*>)\s*<span[^>]*>([^<]+)<\/span>/g,
    )
  ) {
    assert(input.includes('type="radio"'));
    const name = input.match(/ name="([^"]+)"/)?.[1];
    // Preact can serialize the empty string as a bare value attribute.
    const attr = input.match(/ value(?:="([^"]*)")?(?=[\s/>])/);
    assert(name && attr);
    const value = attr[1] ?? "";
    if (name === "deno") options.set(label, value);
    if (input.includes(" checked")) data.append(name, value);
  }
  return { data, options };
}

async function save(data: FormData, expected: RuntimeCompat) {
  const calls: unknown[] = [];
  const api = {
    patch(path: string, body: unknown) {
      calls.push({ path, body });
      return Promise.resolve({ ok: true });
    },
  };
  const response = await handler.POST(
    {
      params,
      state: { api },
      req: new Request("https://jsr.io/@scope/pkg/settings", {
        method: "POST",
        body: data,
      }),
    } as unknown as Parameters<typeof handler.POST>[0],
  );
  assertEquals(response.status, 303);
  assertEquals(calls, [{
    path: "/scopes/scope/packages/pkg",
    body: { runtimeCompat: expected },
  }]);
}

const states = [
  { label: "Compatible", value: "true", compat: { deno: true } },
  { label: "Incompatible", value: "false", compat: { deno: false } },
  { label: "Unknown", value: "", compat: {} },
] as const;

for (const from of states) {
  for (const to of states) {
    if (from === to) continue;
    Deno.test(`runtime compatibility: ${from.label} to ${to.label}`, async () => {
      const other = { browser: true, node: false };
      const { data, options } = runtimeForm({ ...other, ...from.compat });
      assertEquals(data.getAll("deno"), [from.value]);
      const value = options.get(to.label);
      assert(value !== undefined);
      assertEquals(value, to.value);
      data.set("deno", value);
      // PATCH replaces the entire object. Omitting Deno clears a known value.
      await save(data, { ...other, ...to.compat });
    });
  }
}

Deno.test("setting the last known runtime to Unknown sends an empty object", async () => {
  const { data, options } = runtimeForm({ deno: false });
  assertEquals(data.getAll("deno"), ["false"]);
  const value = options.get("Unknown");
  assert(value === "");
  data.set("deno", value);
  await save(data, {});
});
