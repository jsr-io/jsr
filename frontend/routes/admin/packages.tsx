// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import { Table, TableData, TableRow } from "../../components/Table.tsx";
import { assertOk, path } from "../../utils/api.ts";
import { FullPackage, List } from "../../utils/api_types.ts";
import { AdminNav } from "./(_components)/AdminNav.tsx";
import { URLQuerySearch } from "./(_components)/URLQuerySearch.tsx";
import { define } from "../../util.ts";
import twas from "twas";
import { AdminCopyButton } from "./(_islands)/AdminCopyButton.tsx";
import { RecomputeVersionMeta } from "./(_islands)/RecomputeVersionMeta.tsx";
import { EditModal } from "./(_islands)/EditModal.tsx";

function formatSize(bytes: number) {
  return `${Math.round(bytes / 1024 / 1024 * 100) / 100}MB`;
}

export default define.page<typeof handler>(function Packages({ data, url }) {
  return (
    <div class="mb-20">
      <AdminNav currentTab="packages" />
      <URLQuerySearch query={data.query} />
      <Table
        class="mt-8"
        columns={[
          { title: "Scope", class: "w-0", fieldName: "scope" },
          { title: "Name", class: "w-0", fieldName: "name" },
          { title: "Repository", class: "w-0" },
          { title: "Archived", class: "w-0", fieldName: "is_archived" },
          { title: "Featured", class: "w-0", fieldName: "when_featured" },
          {
            title: "File Size Limit",
            class: "w-0",
            fieldName: "file_size_limit",
          },
          {
            title: "Total Size Limit",
            class: "w-0",
            fieldName: "total_size_limit",
          },
          {
            title: "Updated",
            class: "w-0",
            fieldName: "updated_at",
            align: "right",
          },
          {
            title: "Created",
            class: "w-0",
            fieldName: "created_at",
            align: "right",
          },
          { title: "", class: "w-0", align: "right" },
        ]}
        pagination={data}
        sortBy={data.sortBy}
        currentUrl={url}
      >
        {data.packages.map((pkg, i) => (
          <TableRow key={i}>
            <TableData>
              <a
                href={`/admin/scopes?search=${pkg.scope}`}
                class="underline underline-offset-2"
              >
                {pkg.scope}
              </a>
            </TableData>
            <TableData>
              <a
                href={`/@${pkg.scope}/${pkg.name}`}
                class="underline underline-offset-2"
              >
                {pkg.name}
              </a>
            </TableData>
            <TableData flex>
              {pkg.githubRepository && (
                <>
                  <AdminCopyButton
                    value={pkg.githubRepository.id.toString()}
                    label="copy GitHub ID"
                  >
                    ID
                  </AdminCopyButton>
                  <a
                    href={`github.com/${pkg.githubRepository.owner}/${pkg.githubRepository.name}`}
                    class="underline underline-offset-2"
                  >
                    {pkg.githubRepository.owner}/{pkg.githubRepository.name}
                  </a>
                </>
              )}
            </TableData>
            <TableData>
              {String(pkg.isArchived)}
            </TableData>
            <TableData
              title={pkg.whenFeatured
                ? new Date(pkg.whenFeatured).toISOString().slice(0, 10)
                : ""}
            >
              {pkg.whenFeatured && twas(new Date(pkg.whenFeatured).getTime())}
            </TableData>
            <TableData title={`${pkg.quotas.fileSizeLimit} bytes`}>
              {formatSize(pkg.quotas.fileSizeLimit)}
            </TableData>
            <TableData title={`${pkg.quotas.totalSizeLimit} bytes`}>
              {formatSize(pkg.quotas.totalSizeLimit)}
            </TableData>
            <TableData
              title={new Date(pkg.updatedAt).toISOString().slice(0, 10)}
              align="right"
            >
              {twas(new Date(pkg.updatedAt).getTime())}
            </TableData>
            <TableData
              title={new Date(pkg.createdAt).toISOString().slice(0, 10)}
              align="right"
            >
              {twas(new Date(pkg.createdAt).getTime())}
            </TableData>
            <TableData align="right" flex>
              <RecomputeVersionMeta scope={pkg.scope} pkg={pkg.name} />
              <EditModal
                style="primary"
                path={path`/admin/packages/${pkg.scope}/${pkg.name}`}
                title={`Edit package '@${pkg.scope}/${pkg.name}'`}
                fields={[
                  {
                    name: "fileSizeLimit",
                    label: "File Size Limit (bytes)",
                    type: "number",
                    value: pkg.quotas.fileSizeLimit,
                  },
                  {
                    name: "totalSizeLimit",
                    label: "Total Size Limit (bytes)",
                    type: "number",
                    value: pkg.quotas.totalSizeLimit,
                  },
                ]}
              />
            </TableData>
          </TableRow>
        ))}
      </Table>
    </div>
  );
});

export const handler = define.handlers({
  async GET(ctx) {
    const query = ctx.url.searchParams.get("search") || "";
    const sortBy = ctx.url.searchParams.get("sortBy") || "";
    const page = +(ctx.url.searchParams.get("page") || 1);
    const limit = +(ctx.url.searchParams.get("limit") || 20);

    const resp = await ctx.state.api.get<List<FullPackage>>(
      path`/admin/packages`,
      {
        query,
        sortBy,
        page,
        limit,
      },
    );
    assertOk(resp);

    return {
      data: {
        packages: resp.data.items,
        query,
        sortBy,
        page,
        limit,
        total: resp.data.total,
      },
    };
  },
});
