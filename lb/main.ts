// Copyright 2024 the JSR authors. All rights reserved. MIT license.

import type { WorkerEnv } from "./types.ts";
import {
  type ExecutionCtx,
  isBucketCachePath,
  proxyToBackend,
  proxyToR2,
} from "./proxy.ts";
import {
  handleCORSPreflight,
  isCORSPreflight,
  setCORSHeaders,
  setDebugHeaders,
  setSecurityHeaders,
} from "./headers.ts";
import { isBot } from "./bots.ts";
import { trackJSRDownload, trackNPMDownload } from "./analytics.ts";

export type Backend = "api" | "frontend" | "modules" | "npm";
const MODULES = "modules";
const FRONTEND = "frontend";
const API = "api";
const NPM = "npm";

export default {
  async fetch(
    request: Request,
    env: WorkerEnv,
    ctx: ExecutionCtx,
  ): Promise<Response> {
    try {
      const response = await route(request, env, ctx);
      return response;
    } catch (error) {
      console.error("LB error:", error);

      return new Response("Internal Server Error", {
        status: 500,
        headers: {
          "Content-Type": "text/plain",
        },
      });
    }
  },
};

export async function route(
  request: Request,
  env: WorkerEnv,
  ctx?: ExecutionCtx,
): Promise<Response> {
  const url = new URL(request.url);
  const hostname = url.hostname.toLowerCase();

  // Reserved namespace the lb keys its own bucket cache entries under (see
  // BUCKET_CACHE_PREFIX). Nothing is served from here; rejecting it up front —
  // before any backend, and before any cache read or write — keeps a crafted
  // request from planting a response under, or reading, a bucket cache key.
  if (isBucketCachePath(url.pathname)) {
    return new Response("404 - Not Found", {
      status: 404,
      headers: {
        "Content-Type": "text/plain",
      },
    });
  }

  if (hostname === env.API_DOMAIN) {
    return await handleAPIRequest(request, env, true, ctx);
  } else if (hostname === env.NPM_DOMAIN) {
    return await handleNPMRequest(request, env, ctx);
  } else if (hostname === env.ROOT_DOMAIN) {
    return await handleRootRequest(request, env, ctx);
  } else {
    return new Response(`Unknown hostname: ${hostname}`, {
      status: 404,
      headers: {
        "Content-Type": "text/plain",
      },
    });
  }
}

export async function handleAPIRequest(
  request: Request,
  env: WorkerEnv,
  rewritePath: boolean = true,
  ctx?: ExecutionCtx,
): Promise<Response> {
  if (isCORSPreflight(request)) {
    return handleCORSPreflight(API);
  }

  const response = await proxyToBackend(
    request,
    env.API,
    rewritePath ? (path) => `/api${path}` : undefined,
    ctx,
  );

  setSecurityHeaders(response, API);
  setCORSHeaders(response, API);
  setDebugHeaders(response, {
    backend: API,
  });

  return response;
}

function NpmPathRewrite(path: string): string {
  if (path === "/" || path === "/-/ping") {
    return "/root.json";
  }
  return path;
}

export async function handleNPMRequest(
  request: Request,
  env: WorkerEnv,
  ctx?: ExecutionCtx,
): Promise<Response> {
  if (isCORSPreflight(request)) {
    return handleCORSPreflight(NPM);
  }

  const url = new URL(request.url);
  let response = await proxyToR2(
    request,
    env.NPM_BUCKET,
    NpmPathRewrite,
    ctx,
    env.FALLBACK_NPM_URL,
  );

  if (response.status === 404) {
    const match = safeDecodePath(url.pathname)?.match(
      /^\/(?:~\/\d+\/)?@jsr\/([a-z0-9-]+)__([a-z0-9-]+)(?:\/|$)/,
    );
    if (match) {
      const hasAccess = await validatePackageAccess(
        request,
        match[1],
        match[2],
        env,
      );
      if (hasAccess) {
        // Private package responses must never enter the shared edge cache:
        // a cached copy would be served to unauthenticated callers.
        response = await proxyToR2(
          request,
          env.NPM_PRIVATE_BUCKET,
          NpmPathRewrite,
          ctx,
          undefined,
          { skipCache: true },
        );
        // Override the stored (public) cache metadata so no shared cache
        // between here and the client ever stores the private response.
        response.headers.set("Cache-Control", "private, max-age=300");
      }
    }
  }

  setSecurityHeaders(response, NPM);
  setCORSHeaders(response, NPM);
  setDebugHeaders(response, {
    backend: NPM,
  });

  if ((response.ok || response.status === 304) && request.method === "GET") {
    trackNPMDownload(url.pathname, request.headers.get("User-Agent"), env);
  }

  return response;
}

function safeDecodePath(path: string): string | undefined {
  try {
    return decodeURIComponent(path);
  } catch {
    return undefined;
  }
}

const ACCESS_CACHE_TTL_MS = 30_000;
const ACCESS_CACHE_MAX_ENTRIES = 10_000;
const accessCache = new Map<string, number>();

async function validatePackageAccess(
  request: Request,
  scope: string,
  pkg: string,
  env: WorkerEnv,
): Promise<boolean> {
  const authHeader = request.headers.get("Authorization");
  const cookie = request.headers.get("Cookie");
  if (!authHeader && !cookie?.includes("token=")) {
    return false;
  }

  const digest = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(`${authHeader}\n${cookie}\n${scope}/${pkg}`),
  );
  const cacheKey = btoa(String.fromCharCode(...new Uint8Array(digest)));
  const now = Date.now();
  const expiresAt = accessCache.get(cacheKey);
  if (expiresAt !== undefined) {
    if (expiresAt > now) return true;
    accessCache.delete(cacheKey);
  }

  const headers = new Headers();
  if (authHeader) headers.set("Authorization", authHeader);
  if (cookie) headers.set("Cookie", cookie);

  const resp = await env.API.fetch(
    new Request(
      new URL(
        `/api/scopes/${scope}/packages/${pkg}/check-access`,
        request.url,
      ),
      { headers },
    ),
  );
  await resp.body?.cancel();
  if (!resp.ok) return false;

  if (accessCache.size >= ACCESS_CACHE_MAX_ENTRIES) accessCache.clear();
  accessCache.set(cacheKey, now + ACCESS_CACHE_TTL_MS);
  return true;
}

/**
 * By default, requests to jsr.io are proxied to the frontend, which runs
 * as its own Cloudflare Worker bound here via the `FRONTEND` service
 * binding.
 *
 * GET or HEAD requests to jsr.io/@* are routed to the modules bucket if they
 * do no have an 'Accept' header that starts with 'text/html' and either:
 *  - they do not have a 'Sec-Fetch-Dest' header or the value is 'empty'
 *  - they have a 'Sec-Fetch-Dest' header with value 'image' or 'video' and
 *    a 'Sec-Fetch-Site' with value 'same-origin'
 *
 * Additionally, any requests originating from the Googlebot user agent are
 * punched through to the frontend service, never to the modules bucket.
 *
 * These restrictions are in place to prevent users from accessing hosted files
 * in navigation requests, while allowing access to them (even cross-site) when
 * using `fetch`. We disallow loading resources directly from `<img>` and
 * `<video>` tags (unless they are same-origin, to allow rendering them in
 * markdown previews), to prevent hotlinking.
 *
 * Since jsr.io URLs appear in stack traces, and every character counts, we've
 * introduced this complexity and a potential security risk to avoid the extra
 * two characters. This is instead of a simpler, more secure setup using a
 * subdomain like "p.jsr.io", which would map directly onto a bucket.
 *
 * As an additional security mitigation, we add the strictest possible CSP
 * header to all responses served from the modules bucket. This is done in the
 * backend bucket configuration.
 *
 * WARNING: Exercise extreme caution when modifying this. Untrusted files are
 * stored under the /@ prefix. It's crucial that the browser never loads these
 * untrusted files.
 *
 * PRIVATE PACKAGES: For performance, we try public bucket first.
 * On 404, we check if the package is private and validate auth.
 * This keeps public package requests fast with zero overhead.
 */
export async function handleRootRequest(
  request: Request,
  env: WorkerEnv,
  ctx?: ExecutionCtx,
): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname;

  if (isAPIRoute(path)) {
    return await handleAPIRequest(request, env, false, ctx);
  } else if (isBot(request)) {
    return await handleFrontendRoute(request, env, true, ctx);
  } else if (path.startsWith("/@")) {
    if (canAccessModuleFile(request) && isModuleFilePath(path)) {
      return await handleModuleFileRoute(request, env, ctx);
    } else {
      return await handleFrontendRoute(request, env, false, ctx);
    }
  } else {
    return await handleFrontendRoute(request, env, false, ctx);
  }
}

export function canAccessModuleFile(request: Request): boolean {
  const method = request.method;
  const accept = request.headers.get("Accept");
  const secFetchDest = request.headers.get("Sec-Fetch-Dest");

  if (
    (method === "HEAD" || method === "GET") && !accept?.startsWith("text/html")
  ) {
    if (!secFetchDest || secFetchDest === "empty") {
      return true;
    } else if (
      (secFetchDest === "image" || secFetchDest === "video") &&
      request.headers.get("Sec-Fetch-Site") === "same-origin"
    ) {
      return true;
    } else {
      return false;
    }
  } else {
    return false;
  }
}

function isAPIRoute(path: string): boolean {
  return (
    path.startsWith("/api/") ||
    path === "/sitemap.xml" ||
    path === "/sitemap-scopes.xml" ||
    path === "/sitemap-packages.xml" ||
    path.startsWith("/login/") ||
    path.startsWith("/connect/") ||
    path.startsWith("/disconnect/") ||
    path === "/logout"
  );
}

export function isModuleFilePath(path: string): boolean {
  return /^\/@[^/]+\/[^/]+\/(?:meta\.json|\d[^/]*_meta\.json|\d[^/]*\/.*)$/
    .test(
      path,
    );
}

async function handleFrontendRoute(
  request: Request,
  env: WorkerEnv,
  isBot: boolean,
  ctx?: ExecutionCtx,
): Promise<Response> {
  const response = await proxyToBackend(
    request,
    env.FRONTEND,
    undefined,
    ctx,
    true,
  );

  setSecurityHeaders(response, FRONTEND);
  setDebugHeaders(response, {
    backend: FRONTEND,
    isBot,
  });

  return response;
}

/**
 * Serves module files out of the modules bucket, falling back to
 * `FALLBACK_ROOT_URL` for artifacts this instance does not host.
 *
 * The fallback is deliberately limited to artifacts: a package resolved from
 * the fallback at publish time is *linked*, not mirrored, so the API
 * (`/api/scopes/…`, package/version metadata, search) still 404s for it and the
 * frontend links out to the fallback registry instead of rendering a local
 * page. Do not "fix" that by wiring the fallback into the API routes — a
 * package this registry does not have must not appear to be one it does.
 */
async function handleModuleFileRoute(
  request: Request,
  env: WorkerEnv,
  ctx?: ExecutionCtx,
): Promise<Response> {
  const url = new URL(request.url);
  let response = await proxyToR2(
    request,
    env.MODULES_BUCKET,
    undefined,
    ctx,
    env.FALLBACK_ROOT_URL,
  );

  if (response.status === 404) {
    const match = safeDecodePath(url.pathname)?.match(
      /^\/@([a-z0-9-]+)\/([a-z0-9-]+)\//,
    );
    if (match) {
      const hasAccess = await validatePackageAccess(
        request,
        match[1],
        match[2],
        env,
      );
      if (hasAccess) {
        // Private package responses must never enter the shared edge cache:
        // a cached copy would be served to unauthenticated callers.
        response = await proxyToR2(
          request,
          env.MODULES_PRIVATE_BUCKET,
          undefined,
          ctx,
          undefined,
          { skipCache: true },
        );
        // Override the stored (public) cache metadata so no shared cache
        // between here and the client ever stores the private response.
        response.headers.set("Cache-Control", "private, max-age=300");
      }
    }
  }

  setSecurityHeaders(response, MODULES);
  setCORSHeaders(response, MODULES);
  setDebugHeaders(response, {
    backend: MODULES,
  });

  if ((response.ok || response.status === 304) && request.method === "GET") {
    trackJSRDownload(url.pathname, request.headers.get("User-Agent"), env);
  }

  return response;
}
