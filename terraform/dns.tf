// Copyright 2024 the JSR authors. All rights reserved. MIT license.
locals {
  api_domain = "api.${var.domain_name}"
  npm_domain = "npm.${var.domain_name}"
}

// Originless placeholder records (RFC 6666 discard prefix) so Cloudflare
// proxies these hostnames and invokes the `jsr_lb` Workers routes. Proxied
// AAAA records serve both IPv4 and IPv6 at Cloudflare's edge.
resource "cloudflare_dns_record" "aaaa" {
  zone_id = var.cloudflare_zone_id
  name    = "@"
  type    = "AAAA"
  content = "100::"
  proxied = true
  ttl     = 1
}

resource "cloudflare_dns_record" "api_aaaa" {
  zone_id = var.cloudflare_zone_id
  name    = "api"
  type    = "AAAA"
  content = "100::"
  proxied = true
  ttl     = 1
}

resource "cloudflare_dns_record" "npm_aaaa" {
  zone_id = var.cloudflare_zone_id
  name    = "npm"
  type    = "AAAA"
  content = "100::"
  proxied = true
  ttl     = 1
}
