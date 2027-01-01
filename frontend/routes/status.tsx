// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type { ComponentChildren, JSX } from "preact";
import { HttpError, RouteConfig } from "fresh";
import { define } from "../util.ts";
import type {
  PublishApprovals,
  PublishingTask,
  PublishingTaskStatus,
  StagedSource,
} from "../utils/api_types.ts";
import { assertOk, path } from "../utils/api.ts";
import { packageData } from "../utils/data.ts";
import { PackageHeader } from "./package/(_components)/PackageHeader.tsx";
import { PackageNav } from "./package/(_components)/PackageNav.tsx";
import { SourceBrowser } from "./package/(_components)/SourceBrowser.tsx";
import twas from "twas";
import PublishingTaskRequeue from "../islands/PublishingTaskRequeue.tsx";
import TbAlertCircle from "tb-icons/TbAlertCircle";
import TbCheck from "tb-icons/TbCheck";
import TbClockHour3 from "tb-icons/TbClockHour3";
import TbX from "tb-icons/TbX";
import { scopeIAM } from "../utils/iam.ts";
import { describePublishApproval } from "../components/PublishApprovalFields.tsx";
import { format as formatBytes } from "@std/fmt/bytes";

export default define.page<typeof handler>(function PublishingTaskPage({
  data,
  state,
}) {
  const iam = scopeIAM(state, data.member);
  const task = data.publishingTask;
  const approvals = data.approvals;
  const status = statusStyle(task.status);
  const createdAt = new Date(task.createdAt);
  const approved = approvals?.decisions.filter((d) =>
    d.decision === "approve" && d.eligible
  ).length ?? 0;

  return (
    <div class="mb-24">
      {data.files && (
        <>
          <style
            // deno-lint-ignore react-no-danger
            dangerouslySetInnerHTML={{ __html: data.files.comrakCss }}
          />
          <script
            hidden
            // deno-lint-ignore react-no-danger
            dangerouslySetInnerHTML={{ __html: data.files.script }}
            defer
          />
        </>
      )}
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

      <div class="mt-8">
        <div class="flex flex-wrap items-center justify-between gap-4">
          <div class="flex items-center gap-3 min-w-0">
            <div class={`${status.color} rounded-full p-1 shrink-0`}>
              {status.icon}
            </div>
            <h2 class="text-lg sm:text-xl font-semibold truncate">
              Version {task.packageVersion}
            </h2>
          </div>
          <Actions task={task} approvals={approvals} />
        </div>

        <dl class="flex flex-wrap gap-x-10 gap-y-4 mt-6">
          <Meta label="Status">{status.label}</Meta>
          {task.status === "staged" && task.approvalPolicy && (
            <Meta label="Approvals">
              {approved} of {task.approvalPolicy.count}
            </Meta>
          )}
          {task.user && (
            <Meta label="Published by">
              <a class="link" href={`/user/${task.user.id}`}>
                {task.user.name}
              </a>
            </Meta>
          )}
          <Meta label="Uploaded">
            <span title={createdAt.toISOString()}>
              {twas(createdAt.getTime())}
            </span>
          </Meta>
          {approvals && (
            <Meta label="Provenance">
              {approvals.hasProvenance ? "Attested" : "None"}
            </Meta>
          )}
          <Meta label="Task ID">
            <code class="text-sm">{task.id}</code>
          </Meta>
        </dl>

        <Problem task={task} approvals={approvals} />

        {approvals && task.approvalPolicy && (
          <section class="border-t pt-8 mt-8 space-y-4">
            <h2 class="text-lg sm:text-xl font-semibold">Approval</h2>
            <p>
              This version needs approval from{" "}
              <span class="font-semibold">
                {describePublishApproval(task.approvalPolicy)}
              </span>, as required by the{" "}
              {task.approvalPolicy.source === "package" ? "package" : "scope"}
              {" "}
              settings.
              {task.approvalPolicy.excludeAuthor &&
                " The publisher can't approve it."}
            </p>
            <Decisions task={task} approvals={approvals} />
          </section>
        )}

        {approvals && data.files && (
          <section class="border-t pt-8 mt-8 space-y-4">
            <div class="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
              <h2 class="text-lg sm:text-xl font-semibold">Files</h2>
              <span class="text-sm text-secondary">
                {approvals.files.length}{" "}
                {approvals.files.length === 1 ? "file" : "files"}, {formatBytes(
                  approvals.files.reduce((sum, file) => sum + file.size, 0),
                )}
              </span>
            </div>
            {task.status === "staged" && (
              <p>
                These are the exact files that will be published if this version
                is approved.
              </p>
            )}
            <SourceBrowser
              root={`/status/${task.id}/files`}
              path="/"
              source={data.files.source}
              showCode={false}
            />
            {task.tarballHash && (
              <p class="text-sm text-secondary break-all">
                Tarball <code>{task.tarballHash}</code>
              </p>
            )}
          </section>
        )}

        {iam.isStaff && (
          <div class="mt-8">
            <PublishingTaskRequeue publishingTask={task} />
          </div>
        )}
      </div>
    </div>
  );
});

function Actions(
  { task, approvals }: {
    task: PublishingTask;
    approvals: PublishApprovals | null;
  },
) {
  if (task.status === "success") {
    return (
      <a
        class="button-secondary"
        href={`/@${task.packageScope}/${task.packageName}@${task.packageVersion}`}
      >
        View version
      </a>
    );
  }
  if (!approvals || (!approvals.canDecide && !approvals.canDiscard)) {
    return null;
  }
  return (
    <form method="POST" class="flex flex-wrap gap-4">
      {approvals.canDecide
        ? (
          <>
            <button
              type="submit"
              name="action"
              value="reject"
              class="button-danger"
            >
              Reject
            </button>
            <button
              type="submit"
              name="action"
              value="approve"
              class="button-primary"
            >
              Approve
            </button>
          </>
        )
        : (
          <button
            type="submit"
            name="action"
            value="discard"
            class="button-danger"
          >
            Discard version
          </button>
        )}
    </form>
  );
}

function Problem(
  { task, approvals }: {
    task: PublishingTask;
    approvals: PublishApprovals | null;
  },
) {
  let title: string;
  let detail: ComponentChildren;
  if (task.status === "rejected") {
    const rejectedBy = approvals?.decisions
      .filter((d) => d.decision === "reject")
      .map((d) => d.user.name) ?? [];
    title = rejectedBy.length > 0
      ? `Rejected by ${rejectedBy.join(", ")}`
      : "Rejected";
    detail =
      "This version won't be published, and its version number can't be used again.";
  } else if (task.error) {
    title = "Publishing failed";
    detail = (
      <>
        {task.error.message}{" "}
        <code class="text-secondary">({task.error.code})</code>
      </>
    );
  } else {
    return null;
  }
  return (
    <div class="mt-6 rounded border-1.5 border-red-600 bg-red-50 dark:bg-red-950 px-4 py-3">
      <div class="font-semibold text-red-700 dark:text-red-300">{title}</div>
      <p class="mt-1 text-sm break-words">{detail}</p>
    </div>
  );
}

function Decisions(
  { task, approvals }: { task: PublishingTask; approvals: PublishApprovals },
) {
  if (approvals.decisions.length === 0) {
    return task.status === "staged"
      ? <p class="text-secondary">No one has reviewed this version yet.</p>
      : null;
  }
  return (
    <div class="ring-1 ring-jsr-cyan-100 dark:ring-jsr-cyan-900 rounded overflow-hidden">
      <div class="px-5 py-3 border-b border-jsr-cyan-100 dark:border-jsr-cyan-900 bg-jsr-cyan-50 dark:bg-jsr-cyan-950 leading-none">
        <span class="font-semibold">Reviews</span>
      </div>
      <ul class="divide-y divide-jsr-cyan-50 dark:divide-jsr-cyan-950">
        {approvals.decisions.map((decision) => {
          const updatedAt = new Date(decision.updatedAt);
          return (
            <li
              key={decision.user.id}
              class="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 py-3"
            >
              {decision.decision === "approve"
                ? (
                  <TbCheck
                    class="size-5 shrink-0 text-green-600 dark:text-green-400"
                    aria-hidden="true"
                  />
                )
                : (
                  <TbX
                    class="size-5 shrink-0 text-red-600 dark:text-red-400"
                    aria-hidden="true"
                  />
                )}
              <a class="link font-semibold" href={`/user/${decision.user.id}`}>
                {decision.user.name}
              </a>
              <span>
                {decision.decision === "approve" ? "approved" : "rejected"}
              </span>
              {!decision.eligible && (
                <span class="text-sm text-secondary">
                  (not counted)
                </span>
              )}
              <span
                class="ml-auto text-sm text-secondary"
                title={updatedAt.toISOString()}
              >
                {twas(updatedAt.getTime())}
              </span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

function Meta(
  { label, children }: { label: string; children: ComponentChildren },
) {
  return (
    <div>
      <dt class="text-sm font-semibold">{label}</dt>
      <dd class="mt-0.5">{children}</dd>
    </div>
  );
}

function statusStyle(
  status: PublishingTaskStatus,
): { label: string; color: string; icon: JSX.Element } {
  switch (status) {
    case "pending":
    case "processing":
    case "processed":
      return {
        label: status === "pending" ? "Pending" : "Processing",
        color: "bg-blue-400 dark:bg-blue-600",
        icon: <TbClockHour3 class="text-white" />,
      };
    case "staged":
      return {
        label: "Awaiting approval",
        color: "bg-orange-400 dark:bg-orange-600",
        icon: <TbClockHour3 class="text-white" />,
      };
    case "success":
      return {
        label: "Published",
        color: "bg-green-400 dark:bg-green-600",
        icon: <TbCheck class="text-white" />,
      };
    case "failure":
      return {
        label: "Failed",
        color: "bg-red-500 dark:bg-red-600",
        icon: <TbAlertCircle class="text-white" />,
      };
    case "rejected":
      return {
        label: "Rejected",
        color: "bg-red-500 dark:bg-red-600",
        icon: <TbX class="text-white" />,
      };
  }
}

export async function loadPublishingTask(
  state: Parameters<typeof packageData>[0],
  id: string,
) {
  const publishingTaskResp = await state.api.get<PublishingTask>(
    path`/publishing_tasks/${id}`,
  );
  assertOk(publishingTaskResp);

  const res = await packageData(
    state,
    publishingTaskResp.data.packageScope,
    publishingTaskResp.data.packageName,
  );
  if (res === null) {
    throw new HttpError(404, "The package was not found.");
  }

  let approvals: PublishApprovals | null = null;
  if (res.scopeMember && publishingTaskResp.data.approvalPolicy) {
    const approvalsResp = await state.api.get<PublishApprovals>(
      path`/publishing_tasks/${id}/approval`,
    );
    if (approvalsResp.ok) approvals = approvalsResp.data;
  }

  return { res, publishingTask: publishingTaskResp.data, approvals };
}

export const handler = define.handlers({
  async GET(ctx) {
    const { res, publishingTask, approvals } = await loadPublishingTask(
      ctx.state,
      ctx.params.publishingTask,
    );

    let files: StagedSource | null = null;
    if (
      approvals && approvals.files.length > 0 &&
      (publishingTask.status === "staged" ||
        publishingTask.status === "rejected")
    ) {
      const filesResp = await ctx.state.api.get<StagedSource>(
        path`/publishing_tasks/${publishingTask.id}/approval/source`,
      );
      if (filesResp.ok) files = filesResp.data;
    }

    ctx.state.meta = {
      title:
        `${publishingTask.packageVersion} - @${publishingTask.packageScope}/${publishingTask.packageName} - JSR`,
    };
    return {
      data: {
        package: res.pkg,
        downloads: res.downloads,
        member: res.scopeMember,
        publishingTask,
        approvals,
        files,
      },
    };
  },
  async POST(ctx) {
    const form = await ctx.req.formData();
    const action = String(form.get("action"));
    const id = ctx.params.publishingTask;
    let resp;
    switch (action) {
      case "approve":
      case "reject":
        resp = await ctx.state.api.post(
          path`/publishing_tasks/${id}/approval`,
          { decision: action },
        );
        break;
      case "discard":
        resp = await ctx.state.api.post(
          path`/publishing_tasks/${id}/discard`,
          {},
        );
        break;
      default:
        throw new HttpError(400, "Invalid action " + action);
    }
    assertOk(resp);
    return new Response(null, {
      status: 303,
      headers: { Location: `/status/${id}` },
    });
  },
});

export const config: RouteConfig = {
  routeOverride: "/status/:publishingTask",
};
