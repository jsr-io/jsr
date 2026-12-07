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
    # output can hold database values, so it goes to Cloud Logging instead.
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
        "${abspath(path.module)}/../target/release/registry_api" setup 2>&1) || status=$?
      if [ "$status" = 0 ]; then severity=INFO; else severity=ERROR; fi
      gcloud logging write registry-api-setup "$${output:-database setup succeeded}" \
        --project=${var.gcp_project} --severity=$severity || true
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
    }
  }
}
