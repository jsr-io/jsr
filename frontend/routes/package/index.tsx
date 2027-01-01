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
import { describePublishApproval } from "../../components/PublishApprovalFields.tsx";
import TbClockHour3 from "tb-icons/TbClockHour3";
import twas from "twas";

const FRONTEND_ROOT = process.env.FRONTEND_ROOT ?? "http://jsr.test";

export default define.page<typeof handler>(function PackagePage(
  { data, params, state },
) {
  const iam = scopeIAM(state, data.member);

  return (
    <div>
      {data.stagedTasks.length > 0 && (
        <AwaitingApproval tasks={data.stagedTasks} />
      )}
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
    <div class="mb-6 border border-jsr-yellow-500 dark:border-jsr-yellow-700 bg-jsr-yellow-50 dark:bg-jsr-yellow-900/30 rounded divide-y divide-jsr-yellow-200 dark:divide-jsr-yellow-800 dark:text-gray-200">
      {tasks.map((task) => (
        <div
          key={task.id}
          class="flex items-center justify-between max-md:flex-col gap-4 md:gap-2 py-3 px-4"
        >
          <div class="text-sm md:text-base flex items-center gap-4 md:gap-2">
            <TbClockHour3
              class="text-jsr-yellow-500 flex-none"
              aria-hidden="true"
            />
            <span>
              <span class="font-medium">
                Version {task.packageVersion} is waiting for approval
                {task.approvalPolicy &&
                  ` from ${describePublishApproval(task.approvalPolicy)}`}.
              </span>
              {task.user && (
                <span class="text-secondary">
                  {` Uploaded by ${task.user.name} ${
                    twas(new Date(task.createdAt).getTime())
                  }.`}
                </span>
              )}
            </span>
          </div>
          <a
            class="max-md:w-full max-md:text-center button-sm button-primary whitespace-nowrap"
            href={`/status/${task.id}`}
          >
            Review
          </a>
        </div>
      ))}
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
