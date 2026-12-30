// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import {
  deepStrictEqual as assertEquals,
  ok as assert,
} from "node:assert/strict";
import type { ComponentProps } from "preact";
import { renderToString } from "preact-render-to-string";
import { PackageNav } from "./PackageNav.tsx";

type PackageNavProps = ComponentProps<typeof PackageNav>;

function navHrefs(props: PackageNavProps): string[] {
  const html = renderToString(<PackageNav {...props} />);
  return [...html.matchAll(/href="([^"]+)"/g)].map((match) => match[1]);
}

function baseProps(
  overrides: Partial<PackageNavProps>,
): PackageNavProps {
  return {
    currentTab: "Index",
    params: { scope: "std", package: "internal" },
    versionCount: 3,
    dependencyCount: 1,
    dependentCount: 2,
    symbolCount: 5,
    iam: {
      isStaff: false,
      canAdmin: false,
      canWrite: false,
      hasSudo: false,
    },
    latestVersion: "0.225.1",
    ...overrides,
  };
}

Deno.test("files view of the latest version links out unversioned", () => {
  const hrefs = navHrefs(baseProps({
    currentTab: "Files",
    params: { scope: "std", package: "internal", version: "0.225.1" },
  }));
  assertEquals(hrefs, [
    "/@std/internal",
    "/@std/internal/doc",
    "/@std/internal/0.225.1",
    "/@std/internal/versions",
    "/@std/internal/dependencies",
    "/@std/internal/dependents",
    "/@std/internal/score",
  ]);
});

Deno.test("files view of the latest alias links out unversioned", () => {
  const hrefs = navHrefs(baseProps({
    currentTab: "Files",
    params: { scope: "std", package: "internal", version: "latest" },
  }));
  assert(hrefs.includes("/@std/internal"), hrefs.join(", "));
  assert(hrefs.includes("/@std/internal/doc"), hrefs.join(", "));
  assert(hrefs.includes("/@std/internal/dependencies"), hrefs.join(", "));
  assert(!hrefs.includes("/@std/internal@latest"), hrefs.join(", "));
});

Deno.test("files view of an older version keeps its pin", () => {
  const hrefs = navHrefs(baseProps({
    currentTab: "Files",
    params: { scope: "std", package: "internal", version: "0.224.0" },
  }));
  assertEquals(hrefs, [
    "/@std/internal@0.224.0",
    "/@std/internal@0.224.0/doc",
    "/@std/internal/0.224.0",
    "/@std/internal/versions",
    "/@std/internal@0.224.0/dependencies",
    "/@std/internal/dependents",
    "/@std/internal/score",
  ]);
});

Deno.test("explicitly versioned non-files views keep their pin", () => {
  const hrefs = navHrefs(baseProps({
    currentTab: "Index",
    params: { scope: "std", package: "internal", version: "0.225.1" },
  }));
  assertEquals(hrefs, [
    "/@std/internal@0.225.1",
    "/@std/internal@0.225.1/doc",
    "/@std/internal/0.225.1",
    "/@std/internal/versions",
    "/@std/internal@0.225.1/dependencies",
    "/@std/internal/dependents",
    "/@std/internal/score",
  ]);
});

Deno.test("latest alias links out unversioned from non-files views", () => {
  const hrefs = navHrefs(baseProps({
    currentTab: "Index",
    params: { scope: "std", package: "internal", version: "latest" },
  }));
  assertEquals(hrefs, [
    "/@std/internal",
    "/@std/internal/doc",
    "/@std/internal/latest",
    "/@std/internal/versions",
    "/@std/internal/dependencies",
    "/@std/internal/dependents",
    "/@std/internal/score",
  ]);
});

Deno.test("unversioned views link out unversioned", () => {
  const hrefs = navHrefs(baseProps({ currentTab: "Index" }));
  assertEquals(hrefs, [
    "/@std/internal",
    "/@std/internal/doc",
    "/@std/internal/0.225.1",
    "/@std/internal/versions",
    "/@std/internal/dependencies",
    "/@std/internal/dependents",
    "/@std/internal/score",
  ]);
});
