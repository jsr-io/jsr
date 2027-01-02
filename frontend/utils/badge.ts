// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { primaryColor, secondaryColor } from "./colors.ts";

const SHIELDS_TIMEOUT_MS = 5000;

export async function shieldsBadge(requestUrl: URL): Promise<Response> {
  const url = new URL(
    "https://jsr.io" + requestUrl.pathname + requestUrl.search,
  );

  const shieldsUrl = new URL("https://img.shields.io/endpoint");
  shieldsUrl.search = url.search;
  shieldsUrl.searchParams.set("url", url.href);
  shieldsUrl.searchParams.set("logo", "jsr");
  shieldsUrl.searchParams.set("logoSize", "auto");
  shieldsUrl.searchParams.set("cacheSeconds", "300");

  if (!requestUrl.searchParams.has("logoColor")) {
    shieldsUrl.searchParams.set("logoColor", primaryColor);
  }

  let res: Response;
  try {
    res = await fetch(shieldsUrl, {
      signal: AbortSignal.timeout(SHIELDS_TIMEOUT_MS),
    });
  } catch {
    return fallbackBadge();
  }

  if (res.status >= 500) {
    await res.body?.cancel();
    return fallbackBadge();
  }

  return new Response(res.body, {
    status: res.status,
    headers: {
      "access-control-allow-origin": res.headers.get(
        "access-control-allow-origin",
      )!,
      "cache-control": res.headers.get("cache-control")!,
      "content-type": res.headers.get("content-type")!,
    },
  });
}

export function fallbackBadge(): Response {
  const label = "jsr";
  const message = "unavailable";
  const labelWidth = textWidth(label);
  const messageWidth = textWidth(message);
  const width = labelWidth + messageWidth;
  const labelX = labelWidth / 2;
  const messageX = labelWidth + messageWidth / 2;

  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="20" role="img" aria-label="${label}: ${message}">` +
    `<title>${label}: ${message}</title>` +
    `<rect width="${labelWidth}" height="20" fill="${secondaryColor}"/>` +
    `<rect x="${labelWidth}" width="${messageWidth}" height="20" fill="${primaryColor}"/>` +
    `<g font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11" text-anchor="middle">` +
    `<text x="${labelX}" y="14" fill="${primaryColor}">${label}</text>` +
    `<text x="${messageX}" y="14" fill="#fff">${message}</text>` +
    `</g></svg>`;

  return new Response(svg, {
    headers: {
      "access-control-allow-origin": "*",
      "cache-control": "max-age=60",
      "content-type": "image/svg+xml;charset=utf-8",
    },
  });
}

function textWidth(text: string): number {
  return Math.round(text.length * 7 + 12);
}
