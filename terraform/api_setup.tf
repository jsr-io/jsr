// Copyright 2024 the JSR authors. All rights reserved. MIT license.

// Migrates the database and upserts the service account token
// (`registry_api setup`), from the machine running terraform, whenever the
// API's worker version or the migrations change. Everything serving the API
// depends on this, so a new version only starts serving once the schema is
// migrated; nothing sets up on its own (`--setup=false`).

resource "terraform_data" "api_setup" {
  triggers_replace = [
    var.api_image_id,
    cloudflare_worker_version.jsr_api.id,
    sha1(join("", [
      for f in fileset("${path.module}/../shared/migrations", "**") :
      "${f}:${filesha1("${path.module}/../shared/migrations/${f}")}"
    ])),
  ]

  provisioner "local-exec" {
    # Terraform hides the output of a command it gives secrets to, and the
    # output can hold database values, so it goes to a private bucket instead.
    # Only the one-line result, which holds no values, is left for CI to show.
    interpreter = ["/bin/bash", "-c"]
    command     = <<-EOT
      status=0
      output=$(env -i \
        DATABASE_URL="$DATABASE_URL" \
        DB_CLIENT_CERT="$DB_CLIENT_CERT" \
        DB_CLIENT_KEY="$DB_CLIENT_KEY" \
        DB_SERVER_CA="$DB_SERVER_CA" \
        SERVICE_ACCOUNT_TOKEN= \
        NO_COLOR=true \
        "${abspath(path.module)}/../target/release/registry_api" setup \
        2>&1 >"${abspath(path.module)}/api-setup-result.txt") || status=$?
      if [ "$status" = 0 ]; then result=ok; else result=failed; fi
      printf '%s\n' "$${output:-database setup succeeded}" | aws s3 cp - \
        "s3://${cloudflare_r2_bucket.setup_logs.name}/$(date -u +%Y-%m-%dT%H-%M-%SZ)-$result.log" \
        --endpoint-url "https://${var.cloudflare_account_id}.r2.cloudflarestorage.com" \
        --region auto --content-type text/plain || true
      exit $status
    EOT

    environment = {
      # Over the public IP, as Hyperdrive does: only a holder of the client
      # certificate can connect, and the server has to present a certificate
      # of the instance's CA.
      DATABASE_URL   = "postgres://${google_sql_user.api.name}:${google_sql_user.api.password}@${google_sql_database_instance.main_pg15.public_ip_address}/${google_sql_database.database.name}?options=-c%20lock_timeout%3D10s%20-c%20statement_timeout%3D10min"
      DB_CLIENT_CERT = google_sql_ssl_cert.api.cert
      DB_CLIENT_KEY  = google_sql_ssl_cert.api.private_key
      DB_SERVER_CA   = google_sql_database_instance.main_pg15.server_ca_cert[0].cert

      AWS_ACCESS_KEY_ID     = cloudflare_account_token.setup_logs_write.id
      AWS_SECRET_ACCESS_KEY = sha256(cloudflare_account_token.setup_logs_write.value)
    }
  }
}

resource "cloudflare_r2_bucket" "setup_logs" {
  account_id = var.cloudflare_account_id
  name       = "${var.gcp_project}-setup-logs"
  location   = "enam"
}

resource "cloudflare_r2_bucket_lifecycle" "setup_logs" {
  account_id  = var.cloudflare_account_id
  bucket_name = cloudflare_r2_bucket.setup_logs.name

  rules = [{
    id         = "expire"
    enabled    = true
    conditions = { prefix = "" }
    delete_objects_transition = {
      condition = { type = "Age", max_age = 30 * 24 * 60 * 60 }
    }
  }]
}

resource "cloudflare_account_token" "setup_logs_write" {
  account_id = var.cloudflare_account_id
  name       = "${var.gcp_project}-setup-logs-write"

  policies = [{
    effect = "allow"
    permission_groups = [
      { id = "2efd5506f9c8494dacb1fa10a3e7d5b6" }, // Workers R2 Storage Bucket Item Write
    ]
    resources = jsonencode({
      "com.cloudflare.edge.r2.bucket.${var.cloudflare_account_id}_default_${cloudflare_r2_bucket.setup_logs.name}" = "*"
    })
  }]
}
