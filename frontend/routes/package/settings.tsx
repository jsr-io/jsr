// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { HttpError, RouteConfig } from "fresh";
import { asset } from "fresh/runtime";
import type {
  Package,
  PackagePublishApproval,
  PublishApprovalPolicy,
  RuntimeCompat,
  Scope,
} from "../../utils/api_types.ts";
import { assertOk, path } from "../../utils/api.ts";
import { define } from "../../util.ts";
import { PackageGitHubSettings } from "./(_islands)/PackageGitHubSettings.tsx";
import { packageData } from "../../utils/data.ts";
import { PackageHeader } from "./(_components)/PackageHeader.tsx";
import { PackageNav, Params } from "./(_components)/PackageNav.tsx";
import { PackageDescriptionEditor } from "./(_islands)/PackageDescriptionEditor.tsx";
import { RUNTIME_COMPAT_KEYS } from "../../components/RuntimeCompatIndicator.tsx";
import { scopeIAM } from "../../utils/iam.ts";
import {
  describePublishApproval,
  PublishApprovalFields,
  publishApprovalFromForm,
} from "../../components/PublishApprovalFields.tsx";

export default define.page<typeof handler>(
  function Settings({ data, params }) {
    return (
      <div class="mb-20">
        <PackageHeader
          package={data.package}
          downloads={data.downloads}
        />

        <PackageNav
          currentTab="Settings"
          versionCount={data.package.versionCount}
          dependencyCount={data.package.dependencyCount}
          dependentCount={data.package.dependentCount}
          symbolCount={data.package.symbolCount}
          iam={data.iam}
          params={params as unknown as Params}
          latestVersion={data.package.latestVersion}
        />

        <div class="mt-8 flex flex-col gap-12">
          <DescriptionEditor description={data.package.description} />

          <RuntimeCompatEditor runtimeCompat={data.package.runtimeCompat} />

          <GitHubRepository package={data.package} />

          <SelectReadmeSourceEditor source={data.package.readmeSource} />

          <PublishApprovalEditor
            setting={data.package.publishApproval}
            scopePolicy={data.scope?.publishApproval ?? null}
          />

          <ArchivePackage isArchived={data.package.isArchived} />

          <DeletePackage hasVersions={data.package.versionCount > 0} />

          {data.iam.isStaff && (
            <div class="flex flex-col items-start gap-4">
              <div>
                <h2 class="text-xl font-sans font-bold">Staff area</h2>
                <p class="text-secondary max-w-3xl">
                  Feature a package on the homepage.
                </p>
              </div>

              <form method="POST">
                <FeaturePackage package={data.package} />
              </form>
            </div>
          )}
        </div>
      </div>
    );
  },
);

function GitHubRepository(props: { package: Package }) {
  return (
    <div class="flex flex-col items-start gap-4">
      <div>
        <h2 class="text-xl font-sans font-bold">GitHub Repository</h2>
        <p class="text-secondary max-w-3xl">
          The GitHub repository is shown publicly on the package page.
          Specifying a GitHub repository also enables securely publishing from
          GitHub Actions using OIDC — no need to specify tokens or secrets.{" "}
          <a
            href={`/@${props.package.scope}/${props.package.name}/publish#from-ci`}
            class="link"
          >
            Set up publishing from GitHub Actions.
          </a>
        </p>
      </div>

      <PackageGitHubSettings
        scope={props.package.scope}
        package={props.package.name}
        repo={props.package.githubRepository}
      />
    </div>
  );
}

function DescriptionEditor(props: { description: string }) {
  return (
    <form class="flex flex-col items-start gap-4" method="POST">
      <div>
        <h2 class="text-xl font-sans font-bold" id="description">
          Description
        </h2>
        <p class="text-secondary max-w-3xl">
          The package description is shown on the package page and in search
          results.
        </p>
      </div>

      <PackageDescriptionEditor description={props.description} />
    </form>
  );
}

function SelectReadmeSourceEditor(props: { source: "readme" | "jsdoc" }) {
  return (
    <form
      class="flex flex-col items-start gap-4"
      method="POST"
      autocomplete="off"
    >
      <div>
        <h2 class="text-xl font-sans font-bold" id="readme_source">
          Readme Source
        </h2>
        <p class="text-secondary max-w-3xl">
          The source to use to display the content on the main page.
        </p>
      </div>

      <select
        name="source"
        id="readmeSource"
        aria-labelledby="readme_source"
        className="input-container input select w-full max-w-sm block py-2 px-4"
      >
        <option value="readme" selected={props.source === "readme"}>
          Readme
        </option>
        <option value="jsdoc" selected={props.source === "jsdoc"}>
          JSDoc (with Readme fallback)
        </option>
      </select>

      <button
        class="button-primary"
        type="submit"
        name="action"
        value="updateReadmeSource"
      >
        Save changes
      </button>
    </form>
  );
}

function PublishApprovalEditor(
  { setting, scopePolicy }: {
    setting: PackagePublishApproval | null;
    scopePolicy: PublishApprovalPolicy | null;
  },
) {
  const mode = setting === null
    ? "scope"
    : "required" in setting
    ? "off"
    : "policy";
  const policy = setting !== null && "count" in setting ? setting : null;
  return (
    <form
      class="flex flex-col items-start gap-4"
      method="POST"
      autocomplete="off"
    >
      <div>
        <h2 class="text-xl font-sans font-bold" id="publish_approval">
          Approval for new versions
        </h2>
        <p class="text-secondary max-w-3xl">
          Require scope members to approve new versions of this package before
          they can be installed. A package setting replaces the scope setting
          entirely.
        </p>
        <p class="mt-2 max-w-3xl">
          The scope setting is{" "}
          <span class="font-semibold">
            {scopePolicy
              ? `approval from ${describePublishApproval(scopePolicy)}`
              : "no approval"}
          </span>.
        </p>
      </div>

      <select
        name="mode"
        aria-labelledby="publish_approval"
        class="input-container input select w-full max-w-sm block py-2 px-4"
      >
        <option value="scope" selected={mode === "scope"}>
          Use scope setting
        </option>
        <option value="policy" selected={mode === "policy"}>
          Require approval
        </option>
        <option value="off" selected={mode === "off"}>
          No approval
        </option>
      </select>

      <PublishApprovalFields policy={policy ?? scopePolicy} />
      <p class="text-secondary text-sm max-w-3xl -mt-2">
        The number of approvals and approvers only apply when{" "}
        <span class="font-semibold">Require approval</span> is selected.
      </p>

      <button
        class="button-primary"
        type="submit"
        name="action"
        value="updatePublishApproval"
      >
        Save changes
      </button>
    </form>
  );
}

function RuntimeCompatEditor(props: { runtimeCompat: RuntimeCompat }) {
  return (
    <form class="flex flex-col items-start gap-4" method="POST">
      <div>
        <h2 class="text-xl font-sans font-bold" id="runtime_compat">
          Runtime Compat
        </h2>
        <p class="text-secondary max-w-3xl">
          Set which runtimes this package is compatible with. This information
          is shown on the package page and in search results.
        </p>
      </div>

      <div class="max-w-6xl grid md:grid-cols-2 xl:grid-cols-3 gap-8">
        {RUNTIME_COMPAT_KEYS.map(([key, name, icon]) => (
          <RuntimeCompatEditorItem
            key={key}
            id={key}
            name={name}
            icon={icon}
            value={props.runtimeCompat[key]}
          />
        ))}
      </div>

      <button
        class="button-primary"
        type="submit"
        name="action"
        value="updateRuntimeCompat"
      >
        Save changes
      </button>
    </form>
  );
}

function RuntimeCompatEditorItem({ name, id, icon, value }: {
  name: string;
  id: keyof RuntimeCompat;
  icon: string;
  value: boolean | undefined;
}) {
  const options = [
    ["true", "Compatible", value === true],
    ["false", "Incompatible", value === false],
    ["", "Unknown", value === undefined],
  ] as const;

  return (
    <fieldset>
      <legend class="flex items-center gap-2 font-bold">
        <img src={asset(icon)} alt="" class="h-5 w-auto" draggable={false} />
        {name}
      </legend>
      <div class="mt-2 inline-flex overflow-hidden input-container divide-x divide-jsr-cyan-900/30 dark:divide-jsr-gray-600">
        {options.map(([option, label, checked]) => (
          <label key={option} class="cursor-pointer select-none">
            <input
              class="peer sr-only"
              type="radio"
              name={id}
              value={option}
              checked={checked}
            />
            <span
              class="nav-item-text px-3 py-2 text-sm leading-none hover:bg-jsr-cyan-50 dark:hover:bg-jsr-cyan peer-checked:bg-jsr-cyan-200 dark:peer-checked:bg-jsr-cyan-800 peer-checked:text-jsr-cyan-950 dark:peer-checked:text-white peer-checked:font-bold peer-focus-visible:ring-2 ring-inset ring-jsr-cyan-700 dark:ring-cyan-500"
              data-text={label}
            >
              {label}
            </span>
          </label>
        ))}
      </div>
    </fieldset>
  );
}

function ArchivePackage(props: { isArchived: boolean }) {
  if (!props.isArchived) {
    return (
      <form class="flex flex-col items-start gap-4" method="POST">
        <div>
          <h2 class="text-xl font-sans font-bold">Archive package</h2>
          <p class="text-secondary max-w-3xl">
            Archiving a package removes it from search indexing and the scope
            page, making it undiscoverable to users. Additionally, you won't be
            able to publish new versions to this package until you unarchive it.
          </p>
        </div>

        <button
          class="button-danger"
          type="submit"
          name="action"
          value="archivePackage"
        >
          Archive package
        </button>
      </form>
    );
  } else {
    return (
      <form class="flex flex-col items-start gap-4" method="POST">
        <div>
          <h2 class="text-xl font-sans font-bold">Unarchive package</h2>
          <p class="text-secondary max-w-3xl">
            Unarchiving a package restores its availability in search results
            and makes it visible on the scope page again. This also allows you
            to publish new versions to the package.
          </p>
        </div>

        <button
          class="button-danger"
          type="submit"
          name="action"
          value="unarchivePackage"
        >
          Unarchive package
        </button>
      </form>
    );
  }
}

function DeletePackage(props: { hasVersions: boolean }) {
  return (
    <form class="flex flex-col items-start gap-4" method="POST">
      <div>
        <h2 class="text-xl font-sans font-bold">Delete package</h2>
        <p class="text-secondary max-w-3xl">
          A package can only be deleted if it has no published versions. This
          action cannot be undone.
        </p>
      </div>

      <button
        class="button-danger"
        disabled={props.hasVersions}
        type="submit"
        name="action"
        value="deletePackage"
      >
        Delete package
      </button>

      {props.hasVersions && (
        <p class="text-red-600">
          This package cannot be deleted because it has published versions. Only
          empty packages can be deleted.
        </p>
      )}
    </form>
  );
}

function FeaturePackage(props: { package: Package }) {
  if (props.package.whenFeatured) {
    return (
      <button
        class="button-danger"
        type="submit"
        name="action"
        value="isNotFeatured"
      >
        Make NOT featured
      </button>
    );
  }

  return (
    <button
      class="button-primary"
      type="submit"
      name="action"
      value="isFeatured"
    >
      Make featured
    </button>
  );
}

export const handler = define.handlers({
  async GET(ctx) {
    const [user, data] = await Promise.all([
      ctx.state.userPromise,
      packageData(ctx.state, ctx.params.scope, ctx.params.package),
    ]);
    if (user instanceof Response) return user;
    if (!data) throw new HttpError(404, "This package was not found.");

    const { pkg, scopeMember, downloads } = data;

    const iam = scopeIAM(ctx.state, scopeMember, user);

    if (!iam.canAdmin) throw new HttpError(404, "This package was not found.");

    ctx.state.meta = {
      title: `Settings - @${pkg.scope}/${pkg.name} - JSR`,
      description: `@${pkg.scope}/${pkg.name} on JSR${
        pkg.description ? `: ${pkg.description}` : ""
      }`,
    };
    const scopeRes = await ctx.state.api.get<Scope>(path`/scopes/${pkg.scope}`);
    const scope = scopeRes.ok ? scopeRes.data : null;

    return { data: { package: pkg, downloads, iam, scope } };
  },
  async POST(ctx) {
    const req = ctx.req;
    const {
      scope,
      package: packageName,
    } = ctx.params;
    const { api } = ctx.state;
    const data = await req.formData();

    const action = String(data.get("action"));

    switch (action) {
      case "archivePackage": {
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { isArchived: true },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "unarchivePackage": {
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { isArchived: false },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "deletePackage": {
        const deleteRes = await api.delete(
          path`/scopes/${scope}/packages/${packageName}`,
        );
        assertOk(deleteRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}` },
        });
      }
      case "updateDescription": {
        const descriptionRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { description: data.get("description") },
        );
        assertOk(descriptionRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "updateReadmeSource": {
        const sourceRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { readmeSource: data.get("source") },
        );
        assertOk(sourceRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "updateRepo": {
        const owner = String(data.get("owner"));
        const name = String(data.get("repo"));
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { githubRepository: { owner, name } },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "unlinkRepo": {
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { githubRepository: null },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "updateRuntimeCompat": {
        const runtimeCompat: RuntimeCompat = {};
        for (const [key] of RUNTIME_COMPAT_KEYS) {
          const value = data.get(key);
          if (value === "true") {
            runtimeCompat[key] = true;
          } else if (value === "false") {
            runtimeCompat[key] = false;
          }
        }
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { runtimeCompat },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "updatePublishApproval": {
        const mode = String(data.get("mode"));
        const publishApproval: PackagePublishApproval | null = mode === "off"
          ? { required: false }
          : mode === "policy"
          ? publishApprovalFromForm(data)
          : null;
        const res = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { publishApproval },
        );
        assertOk(res);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "isFeatured": {
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { isFeatured: true },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      case "isNotFeatured": {
        const repoRes = await api.patch(
          path`/scopes/${scope}/packages/${packageName}`,
          { isFeatured: false },
        );
        assertOk(repoRes);
        return new Response(null, {
          status: 303,
          headers: { Location: `/@${scope}/${packageName}/settings` },
        });
      }
      default: {
        throw new Error("Invalid action " + action);
      }
    }
  },
});

export const config: RouteConfig = {
  routeOverride: "/@:scope/:package/settings",
};
