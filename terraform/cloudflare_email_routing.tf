// Copyright 2024 the JSR authors. All rights reserved. MIT license.
resource "cloudflare_email_routing_settings" "default" {
  zone_id = var.cloudflare_zone_id
}

resource "cloudflare_email_routing_catch_all" "default" {
  depends_on = [
    cloudflare_email_routing_settings.default,
    cloudflare_workers_deployment.jsr_api,
  ]

  zone_id  = var.cloudflare_zone_id
  name     = "Support tickets"
  enabled  = true
  matchers = [{ type = "all" }]
  actions = [{
    type  = "worker"
    value = [cloudflare_worker.jsr_api.name]
  }]
}
