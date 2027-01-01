// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type {
  PublishApprovalPolicy,
  PublishApprovers,
} from "../utils/api_types.ts";

export function PublishApprovalFields(
  { policy }: { policy: PublishApprovalPolicy | null },
) {
  return (
    <div class="flex flex-col sm:flex-row gap-4 w-full max-w-xl">
      <label class="flex flex-col gap-1 sm:w-40">
        <span class="text-sm font-semibold">Approvals needed</span>
        <input
          type="number"
          name="approvalCount"
          min={1}
          max={20}
          required
          value={policy?.count ?? 1}
          class="input-container input block w-full py-2 px-4"
        />
      </label>
      <label class="flex flex-col gap-1 grow">
        <span class="text-sm font-semibold">Who can approve</span>
        <select
          name="approvers"
          class="input-container input select block w-full py-2 px-4"
        >
          <option value="admins" selected={policy?.approvers !== "members"}>
            Scope admins
          </option>
          <option value="members" selected={policy?.approvers === "members"}>
            All scope members
          </option>
        </select>
      </label>
    </div>
  );
}

export function describePublishApproval(
  policy: { count: number; approvers: PublishApprovers },
): string {
  const who = policy.approvers === "admins" ? "scope admin" : "scope member";
  return `${policy.count} ${who}${policy.count === 1 ? "" : "s"}`;
}

export function publishApprovalFromForm(
  form: FormData,
): PublishApprovalPolicy {
  const count = Number(form.get("approvalCount"));
  const approvers = form.get("approvers") === "members" ? "members" : "admins";
  return { count, approvers, excludeAuthor: true };
}
