// Copyright 2024 the JSR authors. All rights reserved. MIT license.

// The API as an emscripten Worker. The LB and the frontend reach it through
// service bindings (see lb.tf and cloudflare_frontend.tf). The background
// tasks run on a second worker, see cloudflare_api_tasks_worker.tf.

locals {
  api_worker_secrets = {
    "S3_SECRET_KEY"             = local.r2_secret_access_key
    "GITHUB_CLIENT_SECRET"      = var.github_client_secret
    "GITLAB_CLIENT_SECRET"      = var.gitlab_client_secret
    "TURNSTILE_SECRET_KEY"      = cloudflare_turnstile_widget.login.secret
    "POSTMARK_TOKEN"            = var.postmark_token
    "POSTMARK_WEBHOOK_PASSWORD" = var.postmark_webhook_password
    "ALGOLIA_WRITE_API_KEY"     = algolia_api_key.write.key
    "CLOUDFLARE_API_TOKEN"      = var.cloudflare_api_token
  }

  api_worker_envs = {
    for name, value in local.api_envs : name => value
    if !contains(concat(
      keys(local.otlp_envs),
      keys(local.api_worker_secrets),
      # The database is reached through Hyperdrive, which does the TLS, and the
      # queues through bindings.
      [
        "DATABASE_URL", "DB_CLIENT_CERT", "DB_CLIENT_KEY", "METADATA_STRATEGY",
        "PUBLISH_QUEUE_ID", "NPM_TARBALL_BUILD_QUEUE_ID", "EMAIL_QUEUE_ID",
      ],
    ), name)
  }

  # The API worker (api/) and the tasks worker (tasks/) are separate builds.
  api_worker_modules = { for crate in ["api", "tasks"] : crate => [
    {
      name         = "index.js"
      content_file = "${path.module}/../${crate}/build/index.js"
      content_type = "application/javascript+module"
    },
    {
      name         = "index_bg.wasm"
      content_file = "${path.module}/../${crate}/build/index_bg.wasm"
      content_type = "application/wasm"
    },
  ] }

  api_worker_only = {
    api = [
      "GITHUB_CLIENT_ID", "GITHUB_CLIENT_SECRET", "GITLAB_CLIENT_ID",
      "GITLAB_CLIENT_SECRET", "TURNSTILE_SECRET_KEY", "POSTMARK_WEBHOOK_PASSWORD",
      "INBOUND_TRUSTED_AUTHSERV_ID",
    ]
    tasks = ["CLOUDFLARE_ANALYTICS_DATASET", "NPM_TARBALL_BUILD_QUEUE"]
  }

  api_worker_bindings = { for worker, other in { api = "tasks", tasks = "api" } :
    worker => concat(
      [for name, value in local.api_worker_envs : {
        type = "plain_text"
        name = name
        text = value
      } if !contains(local.api_worker_only[other], name)],
      [for name, value in local.api_worker_secrets : {
        type = "secret_text"
        name = name
        text = value
      } if !contains(local.api_worker_only[other], name)],
      [{
        type = "hyperdrive"
        name = "HYPERDRIVE"
        id   = cloudflare_hyperdrive_config.api.id
      }],
      [for bucket in [
        cloudflare_r2_bucket.publishing,
        cloudflare_r2_bucket.modules,
        cloudflare_r2_bucket.docs,
        cloudflare_r2_bucket.npm,
        cloudflare_r2_bucket.ticket_attachments,
        ] : {
        type        = "r2_bucket"
        name        = "R2_${replace(bucket.name, "-", "_")}"
        bucket_name = bucket.name
      }],
      [for name, queue in local.api_queues : {
        type       = "queue"
        name       = queue.binding
        queue_name = cloudflare_queue.api[name].queue_name
      } if !contains(local.api_worker_only[other], queue.binding)],
    )
  }
}

resource "cloudflare_worker" "jsr_api" {
  account_id = var.cloudflare_account_id
  name       = "${var.gcp_project}-jsr-api"

  observability = {
    enabled = true
    logs = {
      enabled            = true
      invocation_logs    = true
      head_sampling_rate = 1
      persist            = true
    }
    traces = {
      enabled            = true
      head_sampling_rate = 1
      persist            = true
    }
  }
}

resource "cloudflare_worker_version" "jsr_api" {
  depends_on = [cloudflare_workers_deployment.jsr_api_tasks]

  account_id          = var.cloudflare_account_id
  worker_id           = cloudflare_worker.jsr_api.id
  main_module         = "index.js"
  compatibility_date  = "2026-09-02"
  compatibility_flags = ["nodejs_compat"]

  placement = {
    region = "gcp:us-central1"
  }

  modules = local.api_worker_modules["api"]
  bindings = concat(local.api_worker_bindings["api"], [
    {
      # For work the API hands to the tasks worker directly, see
      # api/src/task_dispatch.rs.
      type    = "service"
      name    = "TASKS"
      service = cloudflare_worker.jsr_api_tasks.name
    },
  ])
}

resource "cloudflare_workers_deployment" "jsr_api" {
  # Serve the new version only once the database is migrated.
  depends_on = [terraform_data.api_setup]

  account_id  = var.cloudflare_account_id
  script_name = cloudflare_worker.jsr_api.name
  strategy    = "percentage"
  versions = [{
    percentage = 100
    version_id = cloudflare_worker_version.jsr_api.id
  }]
}

resource "google_service_account" "registry_api_worker" {
  account_id   = "registry-api-worker"
  display_name = "service account for the registry_api cloudflare worker"
  project      = var.gcp_project
}

resource "google_cloud_tasks_queue_iam_member" "worker_publishing_tasks" {
  name   = google_cloud_tasks_queue.publishing_tasks.id
  role   = "roles/cloudtasks.enqueuer"
  member = "serviceAccount:${google_service_account.registry_api_worker.email}"
}

resource "google_cloud_tasks_queue_iam_member" "worker_npm_tarball_build_tasks" {
  name   = google_cloud_tasks_queue.npm_tarball_build_tasks.id
  role   = "roles/cloudtasks.enqueuer"
  member = "serviceAccount:${google_service_account.registry_api_worker.email}"
}

resource "google_cloud_tasks_queue_iam_member" "worker_email_delivery" {
  name   = google_cloud_tasks_queue.email_delivery.id
  role   = "roles/cloudtasks.enqueuer"
  member = "serviceAccount:${google_service_account.registry_api_worker.email}"
}

resource "google_service_account_iam_member" "worker_act_as_task_dispatcher" {
  service_account_id = google_service_account.task_dispatcher.name
  role               = "roles/iam.serviceAccountUser"
  member             = "serviceAccount:${google_service_account.registry_api_worker.email}"
}

resource "google_service_account_key" "registry_api_worker" {
  service_account_id = google_service_account.registry_api_worker.name
}

# Named after their fingerprints, so a certificate left behind in the account
# doesn't block creating these: names must be unique, and Cloudflare refuses to
# delete a certificate it still counts as in use. A certificate imported under
# an older name, whose private key Cloudflare never returns, is kept as is; a
# change to the certificate itself still replaces it under the new name.
# Cloudflare stores each certificate with a trailing newline, hence the added one.
resource "cloudflare_mtls_certificate" "db_client" {
  account_id   = var.cloudflare_account_id
  name         = "${var.gcp_project}-db-client-${substr(google_sql_ssl_cert.api.sha1_fingerprint, 0, 8)}"
  ca           = false
  certificates = "${trimspace(google_sql_ssl_cert.api.cert)}\n"
  private_key  = google_sql_ssl_cert.api.private_key

  lifecycle {
    ignore_changes = [name, private_key]
  }
}

resource "cloudflare_mtls_certificate" "db_ca" {
  account_id   = var.cloudflare_account_id
  name         = "${var.gcp_project}-db-ca-${substr(google_sql_database_instance.main_pg15.server_ca_cert[0].sha1_fingerprint, 0, 8)}"
  ca           = true
  certificates = "${trimspace(google_sql_database_instance.main_pg15.server_ca_cert[0].cert)}\n"

  lifecycle {
    ignore_changes = [name]
  }
}

resource "cloudflare_hyperdrive_config" "api" {
  account_id = var.cloudflare_account_id
  name       = "${var.gcp_project}-api"

  origin = {
    scheme   = "postgres"
    host     = google_sql_database_instance.main_pg15.public_ip_address
    port     = 5432
    database = google_sql_database.database.name
    user     = google_sql_user.api.name
    password = google_sql_user.api.password
  }

  mtls = {
    mtls_certificate_id = cloudflare_mtls_certificate.db_client.id
    ca_certificate_id   = cloudflare_mtls_certificate.db_ca.id
    sslmode             = "verify-ca"
  }

  # Cached reads could be up to a minute stale after a publish.
  caching = {
    disabled = true
  }

  # Leaves room under max_connections (150) for the Cloud Run tasks service.
  origin_connection_limit = 100
}
