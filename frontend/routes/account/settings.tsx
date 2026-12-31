// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { HttpError } from "fresh";
import { AccountLayout } from "./(_components)/AccountLayout.tsx";
import { QuotaCard } from "../../components/QuotaCard.tsx";
import { define } from "../../util.ts";
import { TicketModal } from "../../islands/TicketModal.tsx";
import { DeleteAccount } from "./(_islands)/DeleteAccount.tsx";
import { assertOk, path } from "../../utils/api.ts";
import type {
  NotificationSettings,
  Scope,
  ScopeMember,
} from "../../utils/api_types.ts";
import { asset } from "fresh/runtime";

export default define.page<typeof handler>(function AccountInvitesPage({
  data,
}) {
  // @ts-ignore this is possible, typescript just doesnt like it.
  const connectionsCount = !!data.user.githubId + !!data.user.gitlabId;

  return (
    <AccountLayout user={data.user} active="Settings">
      <div class="flex flex-col gap-12">
        <div>
          <h2 class="text-xl mb-2 font-bold">Quotas</h2>
          <div class="flex flex-col gap-8">
            <div class="flex flex-col justify-between gap-4">
              <div class="max-w-xl">
                <p class="text-secondary">
                  Users have certain quotas to help prevent abuse. We are happy
                  to increase your quotas as needed — just send us an increase
                  request.
                </p>
              </div>
              <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
                <QuotaCard
                  title="Created scopes"
                  description="The total number of scopes you have created."
                  limit={data.user.scopeLimit ?? Infinity}
                  usage={data.user.scopeUsage}
                />
              </div>
            </div>
            <div>
              <TicketModal
                user={data.user}
                style="primary"
                kind="user_scope_quota_increase"
                title="Request scope quota increase"
                description={
                  <>
                    <p class="text-secondary">
                      We are unable to increase your scope quota without a valid
                      reason, and we require that you make use of your existing
                      scopes before requesting an increase. Please be aware of
                      the{" "}
                      <a
                        href="/docs/usage-policy#scope-name-squatting"
                        class="link"
                      >
                        scope name squatting policy
                      </a>.
                    </p>
                  </>
                }
                fields={[{
                  name: "message",
                  label: "Reason",
                  type: "textarea",
                  required: true,
                }]}
              >
                Request user quota increase
              </TicketModal>
            </div>
          </div>
        </div>
        <div>
          <h2 class="text-xl mb-2 font-bold">Connected accounts</h2>
          <p class="mt-2 text-secondary max-w-xl">
            You may connect other services at any point, however at least one
            service needs to be connected at any time.
          </p>
          <div class="flex gap-5 mt-4">
            <Connection
              name="GitHub"
              serviceId="github"
              id={data.user.githubId}
              connectionsCount={connectionsCount}
            />
            <Connection
              name="GitLab"
              serviceId="gitlab"
              id={data.user.gitlabId}
              connectionsCount={connectionsCount}
            />
          </div>
        </div>
        <div>
          <h2 class="text-xl mb-2 font-bold">Email notifications</h2>
          <p class="mt-2 text-secondary max-w-xl">
            We can email you whenever a new version of a package is published to
            one of your scopes, so you notice releases you didn't expect.
          </p>
          <form method="POST" class="mt-4 flex flex-col gap-4 max-w-xl">
            <label class="flex items-start gap-3 select-none">
              <input
                type="checkbox"
                name="publishNotifications"
                class="mt-1 dark:bg-jsr-gray-900 dark:border-gray-700"
                checked={data.notifications.publishNotifications}
              />
              <span>
                Email me when a new version is published
                <span class="block text-sm text-secondary">
                  Applies to all your scopes, including ones you join later.
                </span>
              </span>
            </label>
            {data.notifications.publishNotifications &&
              data.notifications.scopes.length > 0 && (
              <fieldset class="ml-7 flex flex-col gap-2">
                <legend class="mb-2 text-sm font-semibold">
                  Scopes to email me about
                </legend>
                {data.notifications.scopes.map((scope) => (
                  <label
                    key={scope.scope}
                    class="flex items-center gap-3 select-none"
                  >
                    <input
                      type="checkbox"
                      name="scope"
                      value={scope.scope}
                      class="dark:bg-jsr-gray-900 dark:border-gray-700"
                      checked={scope.publishNotifications}
                    />
                    <span>@{scope.scope}</span>
                  </label>
                ))}
              </fieldset>
            )}
            <div>
              <button
                type="submit"
                name="action"
                value="notifications"
                class="button-primary"
              >
                Save
              </button>
            </div>
          </form>
        </div>
        <div>
          <h2 class="text-xl mb-2 font-bold">Delete account</h2>
          {data.user.deletionHold
            ? (
              <p class="mt-2 text-secondary max-w-xl">
                Your account cannot be deleted at this time because it is
                subject to a deletion hold, for example due to a pending legal
                or moderation matter. Please contact support for more
                information.
              </p>
            )
            : (
              <>
                <p class="mt-2 text-secondary max-w-xl">
                  You may delete your account at any time. If you delete your
                  account, any scopes that you are the sole owner of will be
                  transferred to a service account. You will not be able to
                  recover your account after deletion.
                </p>
                <DeleteAccount
                  scopes={data.scopes}
                  userName={data.user.name}
                />
              </>
            )}
        </div>
      </div>
    </AccountLayout>
  );
});

export interface ScopeWithMemberCount {
  scope: string;
  memberCount: number;
}

function Connection(
  { name, serviceId, id, connectionsCount }: {
    name: string;
    serviceId: string;
    id: number | null;
    connectionsCount: number;
  },
) {
  if (connectionsCount === 1 && id !== null) {
    return (
      <button disabled class="button-primary" type="button">
        <img class="size-5" src={asset(`/logos/${serviceId}.svg`)} alt="" />
        Disconnect {name}
      </button>
    );
  }

  return (
    <a
      href={`/${id === null ? "" : "dis"}connect/${serviceId}`}
      class="button-primary"
    >
      <img class="size-5" src={asset(`/logos/${serviceId}.svg`)} alt="" />
      {id === null ? "Connect" : "Disconnect"} {name}
    </a>
  );
}

export const handler = define.handlers({
  async GET(ctx) {
    const [currentUser, scopesResp, notificationsResp] = await Promise.all([
      ctx.state.userPromise,
      ctx.state.api.get<Scope[]>(path`/user/scopes`),
      ctx.state.api.get<NotificationSettings>(path`/user/notifications`),
    ]);
    if (currentUser instanceof Response) return currentUser;
    if (!currentUser) throw new HttpError(404, "No signed in user found.");
    assertOk(scopesResp);
    assertOk(notificationsResp);

    const memberResponses = await Promise.all(
      scopesResp.data.map((s) =>
        ctx.state.api.get<ScopeMember[]>(path`/scopes/${s.scope}/members`)
      ),
    );

    const scopes: ScopeWithMemberCount[] = scopesResp.data.map((s, i) => ({
      scope: s.scope,
      memberCount: memberResponses[i].ok ? memberResponses[i].data.length : 0,
    }));

    ctx.state.meta = { title: "Account Settings - JSR" };
    return {
      data: {
        user: currentUser,
        scopes,
        notifications: notificationsResp.data,
      },
    };
  },
  async POST(ctx) {
    const form = await ctx.req.formData();
    const action = String(form.get("action"));
    if (action !== "notifications") {
      throw new Error("Invalid action " + action);
    }
    const current = await ctx.state.api.get<NotificationSettings>(
      path`/user/notifications`,
    );
    assertOk(current);
    const publishNotifications = form.has("publishNotifications");
    if (publishNotifications !== current.data.publishNotifications) {
      const res = await ctx.state.api.patch<NotificationSettings>(
        path`/user/notifications`,
        { publishNotifications },
      );
      assertOk(res);
    }
    if (current.data.publishNotifications) {
      const checked = new Set(form.getAll("scope").map(String));
      const changed = current.data.scopes.filter((scope) =>
        checked.has(scope.scope) !== scope.publishNotifications
      );
      const results = await Promise.all(
        changed.map((scope) =>
          ctx.state.api.patch<NotificationSettings>(
            path`/user/notifications/${scope.scope}`,
            { publishNotifications: checked.has(scope.scope) },
          )
        ),
      );
      results.forEach((res) => assertOk(res));
    }
    return ctx.redirect("/account/settings", 303);
  },
});
