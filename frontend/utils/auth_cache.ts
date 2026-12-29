// Copyright 2024 the JSR authors. All rights reserved. MIT license.

export function withAuthCacheHeaders(
  request: Request,
  response: Response,
): Response {
  const res = new Response(response.body, response);
  res.headers.set("Vary", "Cookie, Authorization");
  if (/(?:^|;)\s*token=/.test(request.headers.get("Cookie") ?? "")) {
    res.headers.set("Cache-Control", "private, no-store");
  }
  return res;
}
