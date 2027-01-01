// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import {
  deepStrictEqual as assertEquals,
  throws as assertThrows,
} from "node:assert/strict";
import { compare, format } from "@std/semver";
import { parseVersion } from "./semver.ts";

Deno.test("parseVersion accepts leading zeros in prerelease identifiers", () => {
  const v = parseVersion("6.1.0-alpha.03");
  assertEquals(v.prerelease, ["alpha", "03"]);
  assertEquals(format(v), "6.1.0-alpha.03");
  assertEquals(compare(v, parseVersion("6.1.0-alpha.5")), 1);
  assertEquals(compare(v, parseVersion("6.1.0")), -1);
});

Deno.test("parseVersion matches std for valid versions", () => {
  const v = parseVersion("1.2.3-beta.4+build.5");
  assertEquals(v.prerelease, ["beta", 4]);
  assertEquals(v.build, ["build", "5"]);
});

Deno.test("parseVersion rejects invalid versions", () => {
  assertThrows(() => parseVersion("1.2"));
  assertThrows(() => parseVersion("01.2.3"));
});
