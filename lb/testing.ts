// Copyright 2024 the JSR authors. All rights reserved. MIT license.

import type { PartialBucket } from "./types.ts";

/** Minimal in-memory R2 bucket stub for testing. */
export function createFakeBucket(
  objects: Record<string, { body: string; contentType?: string }>,
): PartialBucket {
  return {
    head(key: string): Promise<R2Object | null> {
      const obj = objects[key];
      if (!obj) return Promise.resolve(null);
      const size = new TextEncoder().encode(obj.body).byteLength;
      return Promise.resolve({
        key,
        version: "",
        size,
        etag: `"${key}"`,
        httpEtag: `"${key}"`,
        checksums: { toJSON: () => ({}) } as R2Checksums,
        uploaded: new Date(),
        httpMetadata: obj.contentType
          ? { contentType: obj.contentType }
          : undefined,
        customMetadata: undefined,
        range: undefined,
        storageClass: "Standard",
        ssecKeyMd5: undefined,
        writeHttpMetadata(headers: Headers) {
          if (obj.contentType) headers.set("content-type", obj.contentType);
        },
      } as R2Object);
    },

    get(
      key: string,
      _options?: R2GetOptions,
    ): Promise<R2ObjectBody | R2Object | null> {
      const obj = objects[key];
      if (!obj) return Promise.resolve(null);
      const body = new ReadableStream({
        start(controller) {
          controller.enqueue(new TextEncoder().encode(obj.body));
          controller.close();
        },
      });
      const size = new TextEncoder().encode(obj.body).byteLength;
      return Promise.resolve({
        key,
        version: "",
        size,
        etag: `"${key}"`,
        httpEtag: `"${key}"`,
        checksums: { toJSON: () => ({}) } as R2Checksums,
        uploaded: new Date(),
        httpMetadata: obj.contentType
          ? { contentType: obj.contentType }
          : undefined,
        customMetadata: undefined,
        range: undefined,
        storageClass: "Standard",
        ssecKeyMd5: undefined,
        writeHttpMetadata(headers: Headers) {
          if (obj.contentType) headers.set("content-type", obj.contentType);
        },
        body,
        bodyUsed: false,
        arrayBuffer: () => new Response(body).arrayBuffer(),
        bytes: () => new Response(body).bytes(),
        text: () => new Response(body).text(),
        json: <T>() => new Response(body).json() as Promise<T>,
        blob: () => new Response(body).blob(),
      } as R2ObjectBody);
    },
  } as PartialBucket;
}
