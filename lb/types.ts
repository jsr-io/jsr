// Copyright 2024 the JSR authors. All rights reserved. MIT license.

/// <reference types="npm:@cloudflare/workers-types" />

// `deno.worker` lib declares CacheStorage as an interface while
// `@cloudflare/workers-types` declares it as a class — they can't merge.
declare global {
  interface CacheStorage {
    default: Cache;
  }
}

export type PartialBucket = Pick<R2Bucket, "get" | "head">;

export interface WorkerEnv {
  API: Fetcher;

  // The frontend is a sibling Cloudflare Worker, wired up via a service
  // binding rather than an HTTP URL so traffic stays inside Cloudflare.
  FRONTEND: Fetcher;

  ROOT_DOMAIN: string;
  API_DOMAIN: string;
  NPM_DOMAIN: string;

  FALLBACK_ROOT_URL?: string;
  FALLBACK_NPM_URL?: string;

  DOWNLOADS?: AnalyticsEngineDataset;
  NPM_BUCKET: PartialBucket;
  MODULES_BUCKET: PartialBucket;
  NPM_PRIVATE_BUCKET: PartialBucket;
  MODULES_PRIVATE_BUCKET: PartialBucket;
}
