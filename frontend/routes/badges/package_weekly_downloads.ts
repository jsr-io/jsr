// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type { RouteConfig } from "fresh";
import { accepts } from "@std/http/negotiation";
import { PackageDownloads } from "../../utils/api_types.ts";
import { assertOk, path } from "../../utils/api.ts";
import { define } from "../../util.ts";
import { shieldsBadge } from "../../utils/badge.ts";
import { primaryColor, secondaryColor } from "../../utils/colors.ts";
import { numberFormat } from "../../utils/number_format.ts";
import { timeInAWeek } from "../../utils/date.ts";

export const handler = define.handlers({
  async GET(ctx) {
    const req = ctx.req;

    if (
      accepts(req, "application/json", "text/html", "image/*") ===
        "application/json"
    ) {
      const packageResp = await ctx.state.api.get<PackageDownloads>(
        path`/scopes/${ctx.params.scope}/packages/${ctx.params.package}/downloads`,
      );

      if (!packageResp.ok && packageResp.code === "packageNotFound") {
        return new Response(null, { status: 404 });
      }
      assertOk(packageResp);
      const totalCount = packageResp.data.total.reduce(
        (acc, curr) => acc + curr.count,
        0,
      );
      const firstDate = new Date(
        packageResp.data.total.at(0)?.timeBucket ?? "",
      );
      const now = new Date();
      const timeDifference = now.getTime() - firstDate.getTime();
      const weeksDifference = (timeDifference / timeInAWeek) || 1; // If there is only one data point, we assume it's a week
      return Response.json({
        schemaVersion: 1,
        label: "downloads",
        message: `${numberFormat(totalCount / weeksDifference)}/week`,
        labelColor: secondaryColor,
        color: primaryColor,
      });
    } else {
      return shieldsBadge(ctx.url);
    }
  },
});

export const config: RouteConfig = {
  routeOverride: "/badges/@:scope/:package/weekly-downloads",
};
