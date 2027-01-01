// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { HttpError, RouteConfig } from "fresh";
import { define } from "../../util.ts";
import { packageDataWithSource } from "../../utils/data.ts";
import { PackageNav, Params } from "./(_components)/PackageNav.tsx";
import { PackageHeader } from "./(_components)/PackageHeader.tsx";
import { scopeIAM } from "../../utils/iam.ts";
import { SourceBrowser } from "./(_components)/SourceBrowser.tsx";

export default define.page<typeof handler>(function PackagePage(
  { data, params, state },
) {
  const iam = scopeIAM(state, data.member);

  const sourceRoot =
    `/@${params.scope}/${params.package}/${data.selectedVersion.version}`;

  return (
    <div class="mb-20">
      {data.source && (
        <>
          <style
            // deno-lint-ignore react-no-danger
            dangerouslySetInnerHTML={{ __html: data.source.comrakCss }}
          />
          <script
            hidden
            // deno-lint-ignore react-no-danger
            dangerouslySetInnerHTML={{ __html: data.source.script }}
            defer
          />
        </>
      )}
      <PackageHeader
        package={data.package}
        selectedVersion={data.selectedVersion ?? undefined}
        downloads={data.downloads}
      />
      <PackageNav
        currentTab="Files"
        versionCount={data.package.versionCount}
        dependencyCount={data.package.dependencyCount}
        dependentCount={data.package.dependentCount}
        symbolCount={data.selectedVersion?.symbolCount ??
          data.package.symbolCount}
        iam={iam}
        params={params as unknown as Params}
        latestVersion={data.package.latestVersion}
      />

      <div class="pt-8">
        <SourceBrowser
          root={sourceRoot}
          path={data.sourcePath}
          source={data.source?.source ?? null}
          showCode={data.showCode}
        />
      </div>
    </div>
  );
});

const LINE_COL_REGEX = /(.*):(\d+):(\d+)$/;

export const handler = define.handlers({
  async GET(ctx) {
    const originalPath = ctx.params.path;
    ctx.params.path = originalPath.replace(LINE_COL_REGEX, "$1#L$2");
    if (originalPath !== ctx.params.path) {
      return new Response("", {
        status: 302,
        headers: {
          "Location":
            `/@${ctx.params.scope}/${ctx.params.package}/${ctx.params.version}/${ctx.params.path}`,
        },
      });
    }
    let sourcePath = "/" + (ctx.params.path ?? "");
    if (ctx.params.version === "meta.json" && ctx.params.path === "") {
      sourcePath = "meta.json";
      ctx.params.version = "latest";
    }
    if (ctx.params.version.endsWith("_meta.json") && ctx.params.path === "") {
      sourcePath = ctx.params.version;
      ctx.params.version = ctx.params.version.slice(0, -10);
    }
    const res = await packageDataWithSource(
      ctx.state,
      ctx.params.scope,
      ctx.params.package,
      ctx.params.version,
      sourcePath,
    );
    if (res === null) {
      throw new HttpError(
        404,
        "This file or this package version was not found.",
      );
    }

    const {
      pkg,
      scopeMember,
      selectedVersion,
      source,
      downloads,
    } = res;

    ctx.state.meta = {
      title: `${sourcePath} - @${pkg.scope}/${pkg.name} - JSR`,
      description: `@${pkg.scope}/${pkg.name} on JSR${
        pkg.description ? `: ${pkg.description}` : ""
      }`,
    };
    ctx.state.cacheControl = ctx.params.version
      ? "public, max-age=30, s-maxage=3600, stale-while-revalidate=10800"
      : "public, max-age=30, s-maxage=120, stale-while-revalidate=360";

    return {
      data: {
        package: pkg,
        downloads,
        selectedVersion,
        source,
        sourcePath,
        member: scopeMember,
        showCode: ctx.url.searchParams.has("code"),
      },
      headers: { ...(ctx.params.version ? { "X-Robots-Tag": "noindex" } : {}) },
    };
  },
});

export const config: RouteConfig = {
  routeOverride:
    "/@:scope/:package/:version((?:\\d+\\.\\d+\\.\\d+.*?)|meta\.json)/:path*",
};
