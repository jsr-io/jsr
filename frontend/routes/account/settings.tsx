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
import { Table, TableData, TableRow } from "../../components/Table.tsx";
import { asset } from "fresh/runtime";

export default define.page<typeof handler>(function AccountInvitesPage({
  data,
  url,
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
            Get an email whenever a new version of a package is published to a
            scope you are a member of.
          </p>
          <form method="POST" class="mt-4">
            <input
              type="hidden"
              name="value"
              value={String(!data.notifications.publishNotifications)}
            />
            <button
              type="submit"
              name="action"
              value="publishNotifications"
              class={data.notifications.publishNotifications
                ? "button-danger"
                : "button-primary"}
            >
              {data.notifications.publishNotifications ? "Disable" : "Enable"}
              {" "}
              for all scopes
            </button>
          </form>
          {data.notifications.publishNotifications
            ? data.notifications.scopes.length > 0 && (
              <Table
                class="mt-6 max-w-xl"
                columns={[
                  { title: "Scope", class: "w-auto" },
                  { title: "Status", class: "w-0" },
                  { title: "", class: "w-0", align: "right" },
                ]}
                currentUrl={url}
              >
                {data.notifications.scopes.map((scope) => (
                  <TableRow key={scope.scope}>
                    <TableData>
                      <a
                        class="text-jsr-cyan-700 dark:text-cyan-400 hover:text-jsr-cyan-400 hover:underline"
                        href={`/@${scope.scope}`}
                      >
                        @{scope.scope}
                      </a>
                    </TableData>
                    <TableData>
                      {scope.publishNotifications
                        ? (
                          <span class="chip bg-jsr-cyan-200 dark:bg-jsr-cyan-950 select-none">
                            On
                          </span>
                        )
                        : (
                          <span class="chip bg-jsr-gray-100 dark:bg-jsr-gray-900 select-none">
                            Off
                          </span>
                        )}
                    </TableData>
                    <TableData align="right">
                      <form method="POST">
                        <input type="hidden" name="scope" value={scope.scope} />
                        <input
                          type="hidden"
                          name="value"
                          value={String(!scope.publishNotifications)}
                        />
                        <button
                          type="submit"
                          name="action"
                          value="scopePublishNotifications"
                          class="button-sm button-secondary w-24 justify-center"
                          title={`Turn ${
                            scope.publishNotifications ? "off" : "on"
                          } notifications for @${scope.scope}`}
                        >
                          Turn {scope.publishNotifications ? "off" : "on"}
                        </button>
                      </form>
                    </TableData>
                  </TableRow>
                ))}
              </Table>
            )
            : (
              <p class="mt-4 text-secondary max-w-xl">
                Notifications are off for all scopes, including ones you join
                later.
              </p>
            )}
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
    const publishNotifications = form.get("value") === "true";
    let res;
    if (action === "publishNotifications") {
      res = await ctx.state.api.patch<NotificationSettings>(
        path`/user/notifications`,
        { publishNotifications },
      );
    } else if (action === "scopePublishNotifications") {
      const scope = String(form.get("scope"));
      res = await ctx.state.api.patch<NotificationSettings>(
        path`/user/notifications/${scope}`,
        { publishNotifications },
      );
    } else {
      throw new Error("Invalid action " + action);
    }
    assertOk(res);
    return ctx.redirect("/account/settings", 303);
  },
});
