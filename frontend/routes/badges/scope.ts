// Copyright 2024 the JSR authors. All rights reserved. MIT license.
import type { RouteConfig } from "fresh";
import { accepts } from "@std/http/negotiation";
import { define } from "../../util.ts";
import { shieldsBadge } from "../../utils/badge.ts";
import { Scope } from "../../utils/api_types.ts";
import { assertOk, path } from "../../utils/api.ts";
import { primaryColor, secondaryColor } from "../../utils/colors.ts";

export const handler = define.handlers({
  async GET(ctx) {
    const req = ctx.req;

    if (
      accepts(req, "application/json", "text/html", "image/*") ===
        "application/json"
    ) {
      const scopeResp = await ctx.state.api.get<Scope>(
        path`/scopes/${ctx.params.scope}`,
      );

      if (!scopeResp.ok && scopeResp.code === "scopeNotFound") {
        return new Response(null, { status: 404 });
      }
      assertOk(scopeResp);
      return Response.json({
        schemaVersion: 1,
        label: "",
        message: `@${scopeResp.data.scope}`,
        labelColor: secondaryColor,
        color: primaryColor,
      });
    } else {
      return shieldsBadge(ctx.url);
    }
  },
});

export const config: RouteConfig = {
  routeOverride: "/badges/@:scope",
};
