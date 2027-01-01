// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { HttpError, RouteConfig } from "fresh";
import { define } from "../util.ts";
import type { StagedSource } from "../utils/api_types.ts";
import { path } from "../utils/api.ts";
import { PackageHeader } from "./package/(_components)/PackageHeader.tsx";
import { PackageNav } from "./package/(_components)/PackageNav.tsx";
import { SourceBrowser } from "./package/(_components)/SourceBrowser.tsx";
import TbArrowLeft from "tb-icons/TbArrowLeft";
import { scopeIAM } from "../utils/iam.ts";
import { loadPublishingTask } from "./status.tsx";

export default define.page<typeof handler>(function StagedFilesPage({
  data,
  state,
}) {
  const iam = scopeIAM(state, data.member);
  const task = data.publishingTask;

  return (
    <div class="mb-20">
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
      <PackageHeader package={data.package} downloads={data.downloads} />
      <PackageNav
        currentTab="Versions"
        versionCount={data.package.versionCount}
        dependencyCount={data.package.dependencyCount}
        dependentCount={data.package.dependentCount}
        symbolCount={data.package.symbolCount}
        iam={iam}
        params={{ scope: data.package.scope, package: data.package.name }}
        latestVersion={data.package.latestVersion}
      />

      <div class="mt-8 space-y-4">
        <a
          href={`/status/${task.id}`}
          class="link inline-flex items-center gap-1 text-sm"
        >
          <TbArrowLeft class="size-4" />
          Version {task.packageVersion}
        </a>
        <SourceBrowser
          root={`/status/${task.id}/files`}
          path={data.sourcePath}
          source={data.source.source}
          showCode={data.showCode}
        />
      </div>
    </div>
  );
});

export const handler = define.handlers({
  async GET(ctx) {
    const { res, publishingTask, approvals } = await loadPublishingTask(
      ctx.state,
      ctx.params.publishingTask,
    );
    if (!approvals) {
      throw new HttpError(404, "This version has no staged files.");
    }

    const sourcePath = "/" + (ctx.params.path ?? "");
    const sourceResp = await ctx.state.api.get<StagedSource>(
      path`/publishing_tasks/${publishingTask.id}/approval/source`,
      { path: sourcePath },
    );
    if (!sourceResp.ok) {
      throw new HttpError(404, "This file was not found.");
    }

    ctx.state.meta = {
      title:
        `${sourcePath} - ${publishingTask.packageVersion} - @${publishingTask.packageScope}/${publishingTask.packageName} - JSR`,
    };
    return {
      data: {
        package: res.pkg,
        downloads: res.downloads,
        member: res.scopeMember,
        publishingTask,
        source: sourceResp.data,
        sourcePath,
        showCode: ctx.url.searchParams.has("code"),
      },
    };
  },
});

export const config: RouteConfig = {
  routeOverride: "/status/:publishingTask/files/:path*",
};
