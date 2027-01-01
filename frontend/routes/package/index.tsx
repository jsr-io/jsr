// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { HttpError, RouteConfig } from "fresh";
import { define } from "../../util.ts";
import { DocsData, packageDataWithDocs } from "../../utils/data.ts";
import { PackageNav, Params } from "./(_components)/PackageNav.tsx";
import { PackageHeader } from "./(_components)/PackageHeader.tsx";
import { DocsView } from "./(_components)/Docs.tsx";
import { scopeIAM } from "../../utils/iam.ts";
import type { PublishingTask } from "../../utils/api_types.ts";
import { path } from "../../utils/api.ts";

const FRONTEND_ROOT = process.env.FRONTEND_ROOT ?? "http://jsr.test";

export default define.page<typeof handler>(function PackagePage(
  { data, params, state },
) {
  const iam = scopeIAM(state, data.member);

  return (
    <div>
      <PackageHeader
        package={data.package}
        selectedVersion={data.selectedVersion ?? undefined}
        downloads={data.downloads}
      />
      <PackageNav
        currentTab="Index"
        versionCount={data.package.versionCount}
        dependencyCount={data.package.dependencyCount}
        dependentCount={data.package.dependentCount}
        symbolCount={data.selectedVersion?.symbolCount ??
          data.package.symbolCount}
        iam={iam}
        params={params as unknown as Params}
        latestVersion={data.package.latestVersion}
      />

      {data.stagedTasks.length > 0 && (
        <AwaitingApproval tasks={data.stagedTasks} />
      )}

      {data.docs && data.selectedVersion
        ? (
          <DocsView
            docs={data.docs}
            selectedVersion={data.selectedVersion}
            user={state.user}
            scope={data.package.scope}
            pkg={data.package.name}
            showProvenanceBadge
          />
        )
        : data.selectedVersion
        ? (
          <div class="mt-8 text-tertiary text-center">
            Documentation is only available for the{" "}
            <a
              class="link"
              href={`/@${data.package.scope}/${data.package.name}`}
            >
              latest version
            </a>{" "}
            of a package.
          </div>
        )
        : (
          <div class="mt-8 text-tertiary text-center">
            This package has not published{" "}
            {data.package.versionCount > 0
              ? "a usable version"
              : "any versions"} yet.
          </div>
        )}
    </div>
  );
});

function AwaitingApproval({ tasks }: { tasks: PublishingTask[] }) {
  return (
    <div class="mt-6 rounded border-2 border-orange-200 dark:border-orange-900 bg-orange-50 dark:bg-orange-950 py-2 px-3">
      <p class="font-semibold">Awaiting approval</p>
      <ul class="mt-1">
        {tasks.map((task) => (
          <li key={task.id}>
            <a class="link" href={`/status/${task.id}`}>
              {task.packageVersion}
            </a>
            {task.user && (
              <span class="text-secondary">
                {` published by ${task.user.name}`}
              </span>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

export const handler = define.handlers({
  async GET(ctx) {
    const res = await packageDataWithDocs(
      ctx.state,
      ctx.params.scope,
      ctx.params.package,
      ctx.params.version,
      {},
    );
    if (res === null) {
      throw new HttpError(
        404,
        "This package or this package version was not found.",
      );
    }
    if (res instanceof Response) {
      return res;
    }

    const {
      pkg,
      scopeMember,
      selectedVersion,
      docs,
      downloads,
    } = res as DocsData;

    let stagedTasks: PublishingTask[] = [];
    if (scopeMember) {
      const tasksResp = await ctx.state.api.get<PublishingTask[]>(
        path`/scopes/${pkg.scope}/packages/${pkg.name}/publishing_tasks`,
      );
      if (tasksResp.ok) {
        stagedTasks = tasksResp.data.filter((task) => task.status === "staged");
      }
    }

    if (scopeMember && pkg.versionCount === 0 && stagedTasks.length === 0) {
      return new Response(null, {
        status: 303,
        headers: {
          Location: `/@${pkg.scope}/${pkg.name}/publish`,
        },
      });
    }

    ctx.state.meta = {
      title: `@${pkg.scope}/${pkg.name} - JSR`,
      description: `@${pkg.scope}/${pkg.name} on JSR${
        pkg.description ? `: ${pkg.description}` : ""
      }`,
      ogImage: `${FRONTEND_ROOT}/@${pkg.scope}/${pkg.name}/og`,
    };
    ctx.state.cacheControl = ctx.params.version
      ? "public, max-age=30, s-maxage=3600, stale-while-revalidate=10800"
      : "public, max-age=30, s-maxage=120, stale-while-revalidate=360";

    return {
      data: {
        package: pkg,
        downloads,
        selectedVersion,
        docs,
        member: scopeMember,
        stagedTasks,
      },
      headers: { ...(ctx.params.version ? { "X-Robots-Tag": "noindex" } : {}) },
    };
  },
});

export const config: RouteConfig = {
  routeOverride: "/@:scope/:package{@:version}?",
};
