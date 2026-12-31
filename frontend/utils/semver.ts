// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { parse, type SemVer } from "@std/semver";

const VERSION_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;

export function parseVersion(version: string): SemVer {
  try {
    return parse(version);
  } catch (err) {
    const match = version.match(VERSION_RE);
    if (!match) throw err;
    return {
      major: Number(match[1]),
      minor: Number(match[2]),
      patch: Number(match[3]),
      prerelease: match[4]?.split(".").map((id) =>
        /^(0|[1-9]\d*)$/.test(id) ? Number(id) : id
      ) ?? [],
      build: match[5]?.split(".") ?? [],
    };
  }
}
