// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type { RouteConfig } from "fresh";
import { accepts } from "@std/http/negotiation";
import { define } from "../../util.ts";
import { shieldsBadge } from "../../utils/badge.ts";
import { Package } from "../../utils/api_types.ts";
import { assertOk, path } from "../../utils/api.ts";
import { primaryColor, secondaryColor } from "../../utils/colors.ts";

export const handler = define.handlers({
  async GET(ctx) {
    const req = ctx.req;

    if (
      accepts(req, "application/json", "text/html", "image/*") ===
        "application/json"
    ) {
      const packageResp = await ctx.state.api.get<Package>(
        path`/scopes/${ctx.params.scope}/packages/${ctx.params.package}`,
      );

      if (!packageResp.ok && packageResp.code === "packageNotFound") {
        return new Response(null, { status: 404 });
      }
      assertOk(packageResp);
      return Response.json({
        schemaVersion: 1,
        label: "",
        message: packageResp.data.latestVersion ?? "no versions",
        labelColor: secondaryColor,
        color: packageResp.data.latestVersion ? primaryColor : "gray",
      });
    } else {
      return shieldsBadge(ctx.url);
    }
  },
});

export const config: RouteConfig = {
  routeOverride: "/badges/@:scope/:package",
};
