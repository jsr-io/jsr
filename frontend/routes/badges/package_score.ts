// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type { RouteConfig } from "fresh";
import { accepts } from "@std/http/negotiation";
import { Package } from "../../utils/api_types.ts";
import { assertOk, path } from "../../utils/api.ts";
import { define } from "../../util.ts";
import { shieldsBadge } from "../../utils/badge.ts";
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
      if (packageResp.data.score === null) {
        return new Response(null, { status: 404 });
      }
      return Response.json({
        schemaVersion: 1,
        label: "",
        message: `${packageResp.data.score}%`,
        labelColor: secondaryColor,
        color: primaryColor,
      });
    } else {
      return shieldsBadge(ctx.url);
    }
  },
});

export const config: RouteConfig = {
  routeOverride: "/badges/@:scope/:package/score",
};
