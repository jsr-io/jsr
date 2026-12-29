// Copyright 2024 the JSR authors. All rights reserved. MIT license.
locals {
  api_domain = "api.${var.domain_name}"
  npm_domain = "npm.${var.domain_name}"

  google_site_verifications = var.production ? {
    "1" = "\"google-site-verification=svEANNWD2_UcAIXUk5O4W0PsiZw7DTaXeIQJ-Q_X7Ms\""
    "2" = "\"google-site-verification=xZzY-onIFrY14T8D-pgekmwDHLAXkQREJY1PSDAAxXA\""
  } : {}
}

// Existing Cloudflare zones imported into state. Leave `type` and `paused`
// computed so CI tokens (which hold Zone Read, not Zone Write) do not try to
// PATCH the zone if an operator pauses it in the dashboard. To stop managing
// the zone or any imported DNS record below without deleting it, use a
// `removed` block with `lifecycle { destroy = false }`.
resource "cloudflare_zone" "default" {
  account = {
    id = var.cloudflare_account_id
  }
  name = var.domain_name

  lifecycle {
    prevent_destroy = true
  }
}

// Originless placeholder records (RFC 6666 discard prefix) so Cloudflare
// proxies these hostnames and invokes the `jsr_lb` Workers routes. Proxied
// AAAA records serve both IPv4 and IPv6 at Cloudflare's edge.
resource "cloudflare_dns_record" "aaaa" {
  zone_id = cloudflare_zone.default.id
  name    = "@"
  type    = "AAAA"
  content = "100::"
  proxied = true
  ttl     = 1
}

resource "cloudflare_dns_record" "api_aaaa" {
  zone_id = cloudflare_zone.default.id
  name    = "api"
  type    = "AAAA"
  content = "100::"
  proxied = true
  ttl     = 1
}

resource "cloudflare_dns_record" "npm_aaaa" {
  zone_id = cloudflare_zone.default.id
  name    = "npm"
  type    = "AAAA"
  content = "100::"
  proxied = true
  ttl     = 1
}

resource "cloudflare_dns_record" "spf" {
  count = var.production ? 1 : 0

  zone_id = cloudflare_zone.default.id
  name    = "@"
  type    = "TXT"
  content = "\"v=spf1 include:_spf.mx.cloudflare.net include:_spf.google.com include:amazonses.com ~all\""
  ttl     = 1
}

resource "cloudflare_dns_record" "dmarc" {
  count = var.production ? 1 : 0

  zone_id = cloudflare_zone.default.id
  name    = "_dmarc"
  type    = "TXT"
  content = "\"v=DMARC1;p=reject;rua=mailto:e0da73da202942d5bafc68c62767e66e@dmarc-reports.cloudflare.net\""
  ttl     = 1
}

resource "cloudflare_dns_record" "dkim_google" {
  count = var.production ? 1 : 0

  zone_id = cloudflare_zone.default.id
  name    = "google._domainkey"
  type    = "TXT"
  content = "\"v=DKIM1; k=rsa; p=MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCECx9prQVbdIo6PQLA/1HXstrZfsNrwUEZLKcT2iVtfvr5kkGJN0P1a+Vcl6zWLHWlQ+uYmZ0taqNJH2Xn/mfKbnXe03T1eKS5EV8FNMIqjFSWeNLdRzM7X5parOMKnCbl/cbo+Wyg3IZIZxgD7QEVOUSkER2MP0S4AcAuavGWpQIDAQAB\""
  ttl     = 1
}

resource "cloudflare_dns_record" "atproto" {
  count = var.production ? 1 : 0

  zone_id = cloudflare_zone.default.id
  name    = "_atproto"
  type    = "TXT"
  content = "\"did=did:plc:igwrpgflzixw5ucvit27yo2k\""
  ttl     = 1
}

resource "cloudflare_dns_record" "github_org_verification" {
  count = var.production ? 1 : 0

  zone_id = cloudflare_zone.default.id
  name    = "_github-challenge-jsr-io-org"
  type    = "TXT"
  content = "\"ed2b677063\""
  comment = "GitHub organization domain verification for github.com/jsr-io"
  ttl     = 1
}

resource "cloudflare_dns_record" "google_site_verification" {
  for_each = local.google_site_verifications

  zone_id = cloudflare_zone.default.id
  name    = "@"
  type    = "TXT"
  content = each.value
  ttl     = 1
}

resource "cloudflare_email_routing_dns" "default" {
  zone_id = cloudflare_zone.default.id
}

resource "cloudflare_email_routing_catch_all" "default" {
  depends_on = [
    cloudflare_email_routing_dns.default,
    cloudflare_workers_deployment.jsr_api,
  ]

  zone_id  = cloudflare_zone.default.id
  name     = "Support tickets"
  enabled  = true
  matchers = [{ type = "all" }]
  actions = [{
    type  = "worker"
    value = [cloudflare_worker.jsr_api.name]
  }]
}
