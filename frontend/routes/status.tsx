// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { HttpError, RouteConfig } from "fresh";
import { define } from "../util.ts";
import type {
  PublishApprovals,
  PublishingTask,
  PublishingTaskStatus,
} from "../utils/api_types.ts";
import { assertOk, path } from "../utils/api.ts";
import { packageData } from "../utils/data.ts";
import { PackageHeader } from "./package/(_components)/PackageHeader.tsx";
import { PackageNav } from "./package/(_components)/PackageNav.tsx";
import twas from "twas";
import PublishingTaskRequeue from "../islands/PublishingTaskRequeue.tsx";
import TbAlertCircle from "tb-icons/TbAlertCircle";
import TbCheck from "tb-icons/TbCheck";
import TbClockHour3 from "tb-icons/TbClockHour3";
import { scopeIAM } from "../utils/iam.ts";
import StagedFiles from "../islands/StagedFiles.tsx";
import { describePublishApproval } from "../components/PublishApprovalFields.tsx";

export default define.page<typeof handler>(function PackageListPage({
  data,
  state,
}) {
  const iam = scopeIAM(state, data.member);

  return (
    <div class="mb-24 space-y-16">
      <div>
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

        <div class="mt-8 space-y-2">
          <h2 class="text-xl font-sans font-bold">
            Publishing Status
          </h2>
          <div>
            <p>
              <span class="font-semibold">Version:</span>{" "}
              {data.publishingTask.packageVersion}
            </p>
            <p>
              <span class="font-semibold">Task ID:</span>{" "}
              <span class="font-mono">{data.publishingTask.id}</span>
            </p>
            <p>
              <span class="font-semibold">Created:</span>{" "}
              {twas(new Date(data.publishingTask.createdAt).getTime())}
            </p>
            {data.publishingTask.user && (
              <p>
                <span class="font-semibold">Submitter:</span>{" "}
                <a
                  class="link italic"
                  href={`/user/${data.publishingTask.user.id}`}
                >
                  {data.publishingTask.user.name}
                </a>
              </p>
            )}
            <p class="flex items-center gap-1">
              <span class="font-semibold">Status:</span>{" "}
              {StatusToIcon(data.publishingTask.status)}{" "}
              {data.publishingTask.status === "staged"
                ? "awaiting approval"
                : data.publishingTask.status}
            </p>
          </div>

          {data.publishingTask.error &&
            !(data.approvals &&
              data.publishingTask.error.code === "publishRejected") &&
            (
              <div class="bg-red-100 rounded border-2 border-red-200 py-1.5 px-3 flex justify-between gap-3">
                <div class="space-y-1.5">
                  <div class="font-bold text-xl">
                    {data.publishingTask.error.code}
                  </div>
                  <div>
                    {data.publishingTask.error.message}
                  </div>
                </div>
              </div>
            )}

          {data.approvals && (
            <PublishApprovalSection
              task={data.publishingTask}
              approvals={data.approvals}
            />
          )}

          {data.publishingTask.status === "success" && (
            <p>
              <a
                href={`/@${data.publishingTask.packageScope}/${data.publishingTask.packageName}@${data.publishingTask.packageVersion}`}
                class="link"
              >
                View published version
              </a>
            </p>
          )}

          {iam.isStaff && (
            <PublishingTaskRequeue publishingTask={data.publishingTask} />
          )}
        </div>
      </div>
    </div>
  );
});

function PublishApprovalSection(
  { task, approvals }: { task: PublishingTask; approvals: PublishApprovals },
) {
  const policy = task.approvalPolicy;
  if (!policy) return null;
  const rejections = approvals.decisions.filter((d) => d.decision === "reject");
  const counted =
    approvals.decisions.filter((d) => d.decision === "approve" && d.eligible)
      .length;

  return (
    <div class="mt-6 space-y-4">
      <h3 class="text-lg font-semibold">Approval</h3>
      <div class="space-y-1">
        <p>
          This version needs approval from{" "}
          <span class="font-semibold">{describePublishApproval(policy)}</span>,
          as required by the {policy.source === "package" ? "package" : "scope"}
          {" "}
          settings.
          {policy.excludeAuthor && " The publisher can't approve it."}
        </p>
        {task.status === "staged" && (
          <p>
            <span class="font-semibold">Approvals:</span> {counted} of{" "}
            {policy.count}
          </p>
        )}
        <p>
          <span class="font-semibold">Provenance:</span>{" "}
          {approvals.hasProvenance
            ? "this version has a provenance attestation"
            : "no provenance attestation was uploaded"}
        </p>
        {task.tarballHash && (
          <p>
            <span class="font-semibold">Tarball:</span>{" "}
            <span class="font-mono text-sm break-all">{task.tarballHash}</span>
          </p>
        )}
      </div>

      {task.status === "rejected" && rejections.length > 0 && (
        <div class="bg-red-100 dark:bg-red-950 rounded border-2 border-red-200 dark:border-red-900 py-1.5 px-3">
          Rejected by {rejections.map((d) =>
            d.user.name
          ).join(", ")}. This version number can't be published again.
        </div>
      )}

      {approvals.decisions.length > 0 && (
        <ul class="space-y-1">
          {approvals.decisions.map((decision) => (
            <li key={decision.user.id} class="flex items-center gap-2">
              {decision.decision === "approve"
                ? <TbCheck class="size-5 stroke-green-500 stroke-2" />
                : <TbAlertCircle class="size-5 stroke-red-500 stroke-2" />}
              <a class="link" href={`/user/${decision.user.id}`}>
                {decision.user.name}
              </a>
              <span>
                {decision.decision === "approve" ? "approved" : "rejected"}{" "}
                {twas(new Date(decision.updatedAt).getTime())}
              </span>
              {!decision.eligible && (
                <span class="text-secondary text-sm">(not counted)</span>
              )}
            </li>
          ))}
        </ul>
      )}

      {(approvals.canDecide || approvals.canDiscard) && (
        <form method="POST" class="flex flex-wrap gap-4">
          {approvals.canDecide && (
            <>
              <button
                type="submit"
                name="action"
                value="approve"
                class="button-primary"
              >
                Approve
              </button>
              <button
                type="submit"
                name="action"
                value="reject"
                class="button-danger"
              >
                Reject
              </button>
            </>
          )}
          {approvals.canDiscard && !approvals.canDecide && (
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
      )}

      {approvals.files.length > 0 && (
        <div class="space-y-2">
          <h3 class="text-lg font-semibold">Files</h3>
          <p class="text-secondary text-sm">
            These are the exact files that will be published if this version is
            approved.
          </p>
          <StagedFiles
            base={`/@${task.packageScope}/${task.packageName}/${task.packageVersion}`}
            files={approvals.files}
          />
        </div>
      )}
    </div>
  );
}

export function StatusToIcon(status: PublishingTaskStatus) {
  switch (status) {
    case "pending":
    case "processing":
    case "processed":
      return <TbClockHour3 class="size-6 stroke-blue-500 stroke-2" />;
    case "staged":
      return <TbClockHour3 class="size-6 stroke-orange-500 stroke-2" />;
    case "success":
      return <TbCheck class="size-6 stroke-green-500 stroke-2" />;
    case "failure":
    case "rejected":
      return <TbAlertCircle class="size-6 stroke-red-500 stroke-2" />;
  }
}

export const handler = define.handlers({
  async GET(ctx) {
    const publishingTaskResp = await ctx.state.api.get<PublishingTask>(
      path`/publishing_tasks/${ctx.params.publishingTask}`,
    );
    assertOk(publishingTaskResp);

    const res = await packageData(
      ctx.state,
      publishingTaskResp.data.packageScope,
      publishingTaskResp.data.packageName,
    );
    if (res === null) {
      throw new HttpError(404, "The package was not found.");
    }

    let approvals: PublishApprovals | null = null;
    if (res.scopeMember && publishingTaskResp.data.approvalPolicy) {
      const approvalsResp = await ctx.state.api.get<PublishApprovals>(
        path`/publishing_tasks/${ctx.params.publishingTask}/approval`,
      );
      if (approvalsResp.ok) approvals = approvalsResp.data;
    }

    ctx.state.meta = {
      title: `Publishing Task ${publishingTaskResp.data.id} - JSR`,
    };
    return {
      data: {
        package: res.pkg,
        downloads: res.downloads,
        member: res.scopeMember,
        publishingTask: publishingTaskResp.data,
        approvals,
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
