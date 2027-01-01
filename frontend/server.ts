// Copyright 2024 the JSR authors. All rights reserved. MIT license.

// Cloudflare Workers entrypoint. Workers only pass `env` to this fetch
// handler, not into Fresh's route handlers — we publish the bindings
// the frontend code needs via `utils/worker_env.ts`, then delegate to
// the Fresh app. See that module for why this is a globalThis hop
// rather than a regular module-level setter.
import "./utils/unset_env.ts";
import server from "./_fresh/server.js";
import { setWorkerEnv } from "./utils/worker_env.ts";
import { withAuthCacheHeaders } from "./utils/auth_cache.ts";

interface Fetcher {
  fetch: typeof fetch;
}

export default {
  async fetch(request: Request, env: { ASSETS: Fetcher; API: Fetcher }) {
    setWorkerEnv({ assets: env.ASSETS, api: env.API });
    try {
      decodeURI(new URL(request.url).pathname);
    } catch {
      return new Response("Bad Request", { status: 400 });
    }
    return withAuthCacheHeaders(request, await server.fetch(request));
  },
};
