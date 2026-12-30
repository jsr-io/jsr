// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { deepStrictEqual as assertEquals } from "node:assert/strict";
import { withAuthCacheHeaders } from "./auth_cache.ts";

const PUBLIC = "public, max-age=30, s-maxage=300";

Deno.test("anonymous responses keep their Cache-Control", () => {
  const res = withAuthCacheHeaders(
    new Request("https://jsr.io/"),
    new Response("x", { headers: { "Cache-Control": PUBLIC } }),
  );
  assertEquals(res.headers.get("Cache-Control"), PUBLIC);
  assertEquals(res.headers.get("Vary"), "Cookie, Authorization");
});

Deno.test("other cookies ending in token don't count as logged in", () => {
  const res = withAuthCacheHeaders(
    new Request("https://jsr.io/", { headers: { Cookie: "csrftoken=abc" } }),
    new Response("x", { headers: { "Cache-Control": PUBLIC } }),
  );
  assertEquals(res.headers.get("Cache-Control"), PUBLIC);
});

Deno.test("responses to logged-in requests are private", () => {
  for (
    const response of [
      new Response("x", { headers: { "Cache-Control": PUBLIC } }),
      new Response("not found", { status: 404 }),
      Response.redirect("https://jsr.io/login", 303),
    ]
  ) {
    const res = withAuthCacheHeaders(
      new Request("https://jsr.io/", {
        headers: { Cookie: "sudo=1; token=abc" },
      }),
      response,
    );
    assertEquals(res.status, response.status);
    assertEquals(res.headers.get("Cache-Control"), "private, no-store");
    assertEquals(res.headers.get("Vary"), "Cookie, Authorization");
  }
});
