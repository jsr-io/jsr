// Copyright 2024 the JSR authors. All rights reserved. MIT license.

// Migrates the database and upserts the service account token
// (`registry_api setup`), from the machine running terraform, whenever the
// API image, worker version or migrations change. Everything serving the API
// depends on this, so a new version only starts serving once the schema is
// migrated; nothing sets up on its own (`--setup=false`).

resource "terraform_data" "api_setup" {
  triggers_replace = [
    var.api_image_id,
    sha1(join("", [
      for module in flatten(values(local.api_worker_modules)) :
      filesha1(module.content_file)
    ])),
    sha1(join("", [
      for f in fileset("${path.module}/../shared/migrations", "**") :
      "${f}:${filesha1("${path.module}/../shared/migrations/${f}")}"
    ])),
  ]

  provisioner "local-exec" {
    # Setup's output can hold database values, so it goes to a private bucket.
    # The script itself prints nothing: Terraform shows a failed command's
    # output in the public CI log. Only api-setup-result.txt, which holds the
    # binary's one-line result and the upload's key and status, is shown.
    interpreter = ["/bin/bash", "-c"]
    command     = <<-EOT
      exec >/dev/null 2>&1
      result_file="${abspath(path.module)}/api-setup-result.txt"
      log_file=$(mktemp)
      trap 'rm -f "$log_file"' EXIT
      : >"$result_file"

      status=0
      env -i \
        DATABASE_URL="$DATABASE_URL" \
        DB_CLIENT_CERT="$DB_CLIENT_CERT" \
        DB_CLIENT_KEY="$DB_CLIENT_KEY" \
        DB_SERVER_CA="$DB_SERVER_CA" \
        SERVICE_ACCOUNT_TOKEN= \
        NO_COLOR=true \
        "${abspath(path.module)}/../target/release/registry_api" setup \
        >"$result_file" 2>"$log_file" || status=$?
      if [ ! -s "$result_file" ]; then
        echo "database setup exited with status $status" >"$result_file"
      fi
      if [ "$status" = 0 ]; then result=ok; else result=failed; fi

      key="$(date -u +%Y-%m-%dT%H-%M-%SZ)-$${GITHUB_RUN_ID:-local}-$${GITHUB_RUN_ATTEMPT:-0}-$result.log"
      # A new token can take up to a minute to work.
      for attempt in 1 2 3 4 5 6 7; do
        upload_status=0
        AWS_REQUEST_CHECKSUM_CALCULATION=when_required aws s3 cp "$log_file" \
          "s3://${cloudflare_r2_bucket.setup_logs.name}/$key" \
          --endpoint-url "https://${var.cloudflare_account_id}.r2.cloudflarestorage.com" \
          --region auto --content-type text/plain || upload_status=$?
        case "$upload_status" in 0 | 127) break ;; esac
        [ "$attempt" = 7 ] || sleep 10
      done
      echo "log ${cloudflare_r2_bucket.setup_logs.name}/$key, upload exited with status $upload_status" >>"$result_file"
      if [ "$upload_status" != 0 ]; then
        cp "$log_file" "${abspath(path.module)}/api-setup.log"
      fi
      exit $status
    EOT

    environment = {
      # Over the public IP, as Hyperdrive does: only a holder of the client
      # certificate can connect, and the server has to present a certificate
      # of the instance's CA.
      DATABASE_URL   = "postgres://${google_sql_user.api.name}:${google_sql_user.api.password}@${google_sql_database_instance.main_pg15.public_ip_address}/${google_sql_database.database.name}?options=-c%20lock_timeout%3D10s%20-c%20statement_timeout%3D9min"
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
