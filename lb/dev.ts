// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import main from "./main.ts";
import type { WorkerEnv } from "./types.ts";

interface DevEnv extends WorkerEnv {
  FRONTEND_DEV_URL: string;
}

Object.defineProperty(globalThis, "caches", {
  value: { default: undefined },
  configurable: true,
});

export default {
  fetch(
    request: Request,
    env: DevEnv,
    ctx: Parameters<typeof main.fetch>[2],
  ): Promise<Response> {
    const frontend = {
      fetch(req: Request) {
        const url = new URL(req.url);
        const target = new URL(url.pathname + url.search, env.FRONTEND_DEV_URL);
        return fetch(new Request(target, req));
      },
    } as Fetcher;
    return main.fetch(request, { ...env, FRONTEND: frontend }, ctx);
  },
};
