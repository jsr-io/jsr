// Copyright 2024 the JSR authors. All rights reserved. MIT license.

mod analysis;
mod config;
mod errors;
mod npm;
mod publish;
mod tarball;
mod tasks;

#[cfg(test)]
mod test;

use axum::Router;
use clap::Parser;
#[cfg(not(target_arch = "wasm32"))]
use std::net::SocketAddr;
use std::time::Duration;
use url::Url;

use tasks::AnalyticsEngineConfig;
use tasks::NpmTarballBuildQueue;
use tasks::tasks_router;

use shared::FallbackRegistryUrl;
use shared::NpmUrl;
use shared::PublishQueue;
use shared::RegistryUrl;
use shared::db::Database;
use shared::emails::EmailQueue;
use shared::emails::EmailSender;
use shared::external::algolia::AlgoliaClient;
use shared::external::cloudflare::CachePurge;
use shared::queue;
use shared::queue::Queue;
use shared::router;
use shared::router::App;
use shared::router::Data;
use shared::s3;
use shared::s3::Buckets;
use shared::traced_router::TracedRouterService;
use shared::tracing::TracingExportTarget;
use shared::tracing::setup_tracing;
use shared::webhooks::Webhooks;

use crate::config::Config;

pub struct MainRouterOptions {
  database: Database,
  buckets: Buckets,
  algolia_client: Option<AlgoliaClient>,
  email_sender: Option<EmailSender>,
  license_store: shared::util::LicenseStore,
  registry_url: Url,
  npm_url: Url,
  fallback_registry_url: Option<Url>,
  publish_queue: Option<Queue>,
  npm_tarball_build_queue: Option<Queue>,
  email_queue: Option<Queue>,
  analytics_engine_config: Option<(
    shared::external::cloudflare::AnalyticsEngineClient,
    /* dataset_name */ String,
  )>,
  cache_purge_client: Option<shared::external::cloudflare::CachePurgeClient>,
  webhooks: Webhooks,
}

fn main_router(
  MainRouterOptions {
    database,
    buckets,
    algolia_client,
    email_sender,
    license_store,
    registry_url,
    npm_url,
    fallback_registry_url,
    publish_queue,
    npm_tarball_build_queue,
    email_queue,
    analytics_engine_config,
    cache_purge_client,
    webhooks,
  }: MainRouterOptions,
) -> App {
  let data = Data::default()
    .with(database)
    .with(buckets)
    .with(algolia_client)
    .with(email_sender)
    .with(license_store)
    .with(RegistryUrl(registry_url))
    .with(NpmUrl(npm_url))
    .with(FallbackRegistryUrl(fallback_registry_url))
    .with(PublishQueue(publish_queue))
    .with(NpmTarballBuildQueue(npm_tarball_build_queue))
    .with(EmailQueue(email_queue))
    .with(AnalyticsEngineConfig(analytics_engine_config))
    .with(CachePurge(cache_purge_client))
    .with(webhooks);

  // The api addresses the handlers under `/tasks`.
  router::app(Router::new().nest("/tasks", tasks_router()), data)
}

async fn build_router(config: Config) -> App {
  main_router(build_options(config).await)
}

async fn connect_database(config: &Config) -> Database {
  let db_tls = match (&config.db_client_cert, &config.db_client_key) {
    (Some(client_cert), Some(client_key)) => Some(shared::db::DbTls {
      client_cert: client_cert.clone(),
      client_key: client_key.clone(),
      server_ca: None,
    }),
    _ => None,
  };
  Database::connect(
    &config.database_url,
    config.database_pool_size,
    Duration::from_secs(15),
    db_tls,
  )
  .await
  .unwrap()
}

/// Connects to everything the tasks use.
async fn build_options(config: Config) -> MainRouterOptions {
  // Treat a present-but-empty OTLP_ENDPOINT as unset: clap parses an empty env
  // var as Some(""), which would otherwise build a schemeless endpoint and
  // panic the exporter at boot. Filtering here means empty == export disabled.
  let export_target = if let Some(endpoint) = config
    .otlp_endpoint
    .clone()
    .filter(|s| !s.trim().is_empty())
  {
    TracingExportTarget::Otlp {
      endpoint,
      headers: shared::tracing::parse_otlp_headers(
        config.otlp_headers.as_deref(),
      ),
    }
  } else {
    TracingExportTarget::None
  };
  setup_tracing(
    "tasks",
    export_target,
    config.deployment_environment.clone(),
  )
  .await;

  let database = connect_database(&config).await;

  let s3_client = s3::S3Client::new(
    &config.s3_endpoint,
    config.s3_region,
    config.s3_access_key,
    config.s3_secret_key,
  )
  .unwrap();

  let publishing_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(&s3_client, config.publishing_bucket).unwrap(),
  );
  let modules_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(&s3_client, config.modules_bucket).unwrap(),
  );
  let docs_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(&s3_client, config.docs_bucket).unwrap(),
  );
  let npm_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(&s3_client, config.npm_bucket).unwrap(),
  );
  let ticket_attachments_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(&s3_client, config.ticket_attachments_bucket).unwrap(),
  );
  let buckets = Buckets {
    publishing_bucket,
    modules_bucket,
    docs_bucket,
    npm_bucket,
    ticket_attachments_bucket,
  };

  let publish_queue = queue::binding("PUBLISH_QUEUE");
  let npm_tarball_build_queue = queue::binding("NPM_TARBALL_BUILD_QUEUE");
  let email_queue = queue::binding("EMAIL_QUEUE");
  let webhooks = Webhooks::new(
    queue::binding("WEBHOOK_QUEUE"),
    config.webhook_secret_encryption_key.clone(),
    config.registry_url.clone(),
  );

  let cache_purge_client = match (
    config.cloudflare_zone_id.clone(),
    config.cloudflare_api_token.clone(),
  ) {
    (Some(zone_id), Some(api_token)) => Some(
      shared::external::cloudflare::CachePurgeClient::new(zone_id, api_token),
    ),
    _ => None,
  };

  let analytics_engine_config = match (
    config.cloudflare_account_id,
    config.cloudflare_api_token,
    config.cloudflare_analytics_dataset,
  ) {
    (Some(account_id), Some(api_token), Some(dataset_name)) => Some((
      shared::external::cloudflare::AnalyticsEngineClient::new(
        account_id, api_token,
      ),
      dataset_name,
    )),
    _ => None,
  };
  let algolia_client = if let Some(algolia_app_id) = config.algolia_app_id {
    Some(AlgoliaClient::new(
      algolia_app_id,
      config
        .algolia_write_api_key
        .expect("algolia_app_id was provided but no algolia_write_api_key"),
      config
        .algolia_packages_index
        .expect("algolia_app_id was provided but no algolia_packages_index"),
      config
        .algolia_symbols_index
        .expect("algolia_app_id was provided but no algolia_symbols_index"),
    ))
  } else {
    None
  };

  let email_sender = config.postmark_token.map(|token| {
    EmailSender::from_postmark_token(
      token,
      config
        .email_from
        .expect("email_from must be set when postmark_token is set"),
      config
        .email_from_name
        .expect("email_from_name must be set when postmark_token is set"),
    )
  });

  let license_store = shared::util::license_store();

  MainRouterOptions {
    database,
    buckets,
    algolia_client,
    email_sender,
    license_store,
    registry_url: config.registry_url,
    npm_url: config.npm_url,
    fallback_registry_url: config.fallback_registry_url,
    publish_queue,
    npm_tarball_build_queue,
    email_queue,
    analytics_engine_config,
    cache_purge_client,
    webhooks,
  }
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::main]
async fn main() {
  dotenvy::from_filename(".env.local").ok();
  dotenvy::dotenv().ok();
  // The services share their configuration in local development.
  dotenvy::from_filename("../api/.env.local").ok();
  dotenvy::from_filename("../api/.env").ok();
  let config = Config::parse();
  println!("{config:?}");
  let port = config.port;

  let router = build_router(config).await;

  // Create a Service from the router above to handle incoming requests.
  let service = TracedRouterService::new(router, true);

  // The address on which the server will be listening.
  let addr = SocketAddr::from(([0, 0, 0, 0], port));
  let listener = tokio::net::TcpListener::bind(addr).await.unwrap();

  // The bound address, since `--port=0` lets the OS pick one: the api's test
  // harness starts this binary that way and reads the port off this line.
  println!(
    "Tasks server is running on: {}",
    listener.local_addr().unwrap()
  );
  if let Err(err) =
    axum::serve(listener, axum::ServiceExt::into_make_service(service)).await
  {
    eprintln!("Server error: {}", err);
  }
}

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(target_arch = "wasm32")]
mod worker {
  use super::*;
  use ::worker::MessageBatch;
  use ::worker::MessageExt;
  use shared::worker_js;
  use std::sync::atomic::AtomicU64;
  use std::sync::atomic::Ordering;
  use tower::ServiceExt;
  use wasm_bindgen::prelude::*;

  static HEAVY_TASK_STARTED_MS: AtomicU64 = AtomicU64::new(0);
  const HEAVY_TASK_LEASE_MS: u64 = 15 * 60 * 1000;
  const BUSY: u16 = 429;

  struct HeavyTask(u64);

  impl HeavyTask {
    fn start() -> Option<Self> {
      let now = js_sys::Date::now() as u64;
      let current = HEAVY_TASK_STARTED_MS.load(Ordering::Acquire);
      if current != 0 && now.saturating_sub(current) < HEAVY_TASK_LEASE_MS {
        return None;
      }
      HEAVY_TASK_STARTED_MS
        .compare_exchange(current, now, Ordering::Acquire, Ordering::Relaxed)
        .ok()
        .map(|_| Self(now))
    }
  }

  impl Drop for HeavyTask {
    fn drop(&mut self) {
      let _ = HEAVY_TASK_STARTED_MS.compare_exchange(
        self.0,
        0,
        Ordering::Release,
        Ordering::Relaxed,
      );
    }
  }

  fn busy_delay_seconds() -> u32 {
    15 + (js_sys::Math::random() * 30.0) as u32
  }

  #[derive(serde::Serialize, serde::Deserialize)]
  #[serde(untagged)]
  enum PublishMessage {
    New(uuid::Uuid),
    Deferred { id: uuid::Uuid, attempts: u32 },
  }

  async fn defer(
    queue: &str,
    body: &impl serde::Serialize,
  ) -> Result<(), anyhow::Error> {
    let queue = queue::binding(queue)
      .ok_or_else(|| anyhow::anyhow!("{queue} not bound"))?;
    queue
      .send_delayed(serde_json::to_vec(body)?.into(), busy_delay_seconds())
      .await
  }

  async fn run_task(
    route: &str,
    body: Option<Vec<u8>>,
    attempts: u32,
  ) -> Result<bool, anyhow::Error> {
    let mut request = shared::util::shared_http_client()
      .post(format!("https://tasks/tasks/{route}"))
      .header("X-CloudTasks-TaskRetryCount", attempts);
    if let Some(body) = body {
      request = request
        .header("content-type", "application/json")
        .body(body);
    }
    let response = worker_js::fetch_service("SELF", request.build()?)
      .await
      .map_err(anyhow::Error::msg)?;
    let status = response.status();
    if status.as_u16() == BUSY {
      return Ok(false);
    }
    if !status.is_success() {
      let body = response.text().await.unwrap_or_default();
      anyhow::bail!("tasks/{route} responded {status}: {body}");
    }
    Ok(true)
  }

  /// Sets up the process for an invocation, each of which runs on its own
  /// tokio runtime, so nothing (the DB connection included) can be reused
  /// across invocations.
  fn config(env: JsValue) -> Result<Config, JsValue> {
    worker_js::env_into_process(&env);
    worker_js::set_env(env);
    if let Some(url) = worker_js::hyperdrive_database_url() {
      // SAFETY: single-threaded emscripten worker; no other threads race here.
      unsafe { std::env::set_var("DATABASE_URL", url) };
    }
    Config::try_parse_from(["registry_api_tasks"])
      .map_err(|e| JsValue::from_str(&format!("config: {e}")))
  }

  async fn touch_publishing_task(
    request: &web_sys::Request,
    env: JsValue,
  ) -> Result<(), JsValue> {
    let body = wasm_bindgen_futures::JsFuture::from(request.text()?)
      .await?
      .as_string()
      .unwrap_or_default();
    let id: uuid::Uuid = serde_json::from_str(&body)
      .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let config = config(env)?;
    worker_js::AssertSend(async {
      connect_database(&config)
        .await
        .touch_publishing_task(id)
        .await
    })
    .await
    .map_err(|e| JsValue::from_str(&e.to_string()))
  }

  /// Serves `/tasks/*` to the api worker, which reaches this worker through
  /// its `TASKS` service binding.
  #[wasm_bindgen(experimental_tokio = "isolated")]
  pub async fn fetch(
    request: web_sys::Request,
    env: JsValue,
    _ctx: JsValue,
  ) -> Result<web_sys::Response, JsValue> {
    let path = Url::parse(&request.url())
      .map(|url| url.path().to_owned())
      .unwrap_or_default();
    let _running = if matches!(
      path.as_str(),
      "/tasks/publish"
        | "/tasks/npm_tarball_build"
        | "/tasks/recompute_version_meta"
    ) {
      let Some(running) = HeavyTask::start() else {
        if path == "/tasks/publish"
          && let Err(err) = touch_publishing_task(&request, env).await
        {
          eprintln!("touching publishing task: {err:?}");
        }
        let init = web_sys::ResponseInit::new();
        init.set_status(BUSY);
        return web_sys::Response::new_with_opt_str_and_init(None, &init);
      };
      Some(running)
    } else {
      None
    };
    let config = config(env)?;
    // Keeps the invocation's span active on every poll: the spans the request
    // starts are parented under whichever span is active.
    shared::worker_spans::in_active_span(worker_js::with_background(async {
      let app = build_router(config).await;
      let hyper_req = worker_js::to_hyper_request(request).await?;
      let Ok(hyper_resp) =
        TracedRouterService::new(app, true).oneshot(hyper_req).await;
      worker_js::to_web_response(hyper_resp).await
    }))
    .await
  }

  /// An error leaves a message unacknowledged, so the queue delivers it again
  /// after the consumer's `retry_delay`.
  #[wasm_bindgen(experimental_tokio = "isolated")]
  pub async fn queue(
    batch: worker_sys::MessageBatch,
    env: JsValue,
    _ctx: JsValue,
  ) -> Result<(), JsValue> {
    fn error(err: impl std::fmt::Display) -> JsValue {
      JsValue::from_str(&err.to_string())
    }

    worker_js::set_env(env);
    shared::worker_spans::in_active_span(async {
      let queue = String::from(batch.queue()?);
      if queue.ends_with("-publish") {
        for message in MessageBatch::<PublishMessage>::from(batch).iter() {
          let message = message.map_err(error)?;
          let (id, previous_attempts) = match *message.body() {
            PublishMessage::New(id) => (id, 0),
            PublishMessage::Deferred { id, attempts } => (id, attempts),
          };
          // `attempts` is 1 on the first delivery.
          let attempts =
            previous_attempts + message.attempts().saturating_sub(1);
          let body = serde_json::to_vec(&id).map_err(error)?;
          if !run_task("publish", Some(body), attempts)
            .await
            .map_err(error)?
          {
            defer("PUBLISH_QUEUE", &PublishMessage::Deferred { id, attempts })
              .await
              .map_err(error)?;
          }
          message.ack();
        }
      } else if queue.ends_with("-npm-tarball-build") {
        for message in
          MessageBatch::<tasks::NpmTarballBuildJob>::from(batch).iter()
        {
          let message = message.map_err(error)?;
          let body = serde_json::to_vec(message.body()).map_err(error)?;
          if !run_task("npm_tarball_build", Some(body), 0)
            .await
            .map_err(error)?
          {
            defer("NPM_TARBALL_BUILD_QUEUE", message.body())
              .await
              .map_err(error)?;
          }
          message.ack();
        }
      } else if queue.ends_with("-email") {
        for message in
          MessageBatch::<shared::emails::SendEmailTask>::from(batch).iter()
        {
          let message = message.map_err(error)?;
          let body = serde_json::to_vec(message.body()).map_err(error)?;
          if !run_task("send_email", Some(body), 0).await.map_err(error)? {
            return Err(error("tasks/send_email was busy"));
          }
          message.ack();
        }
      } else if queue.ends_with("-webhook") {
        for message in
          MessageBatch::<shared::webhooks::WebhookDispatchTask>::from(batch)
            .iter()
        {
          let message = message.map_err(error)?;
          let body = serde_json::to_vec(message.body()).map_err(error)?;
          if !run_task("webhook_dispatch", Some(body), 0)
            .await
            .map_err(error)?
          {
            return Err(error("tasks/webhook_dispatch was busy"));
          }
          message.ack();
        }
      } else {
        return Err(error(format!("unknown queue {queue}")));
      }
      Ok(())
    })
    .await
  }

  #[wasm_bindgen(experimental_tokio = "isolated")]
  pub async fn scheduled(
    controller: JsValue,
    env: JsValue,
    _ctx: JsValue,
  ) -> Result<(), JsValue> {
    worker_js::set_env(env);
    let cron = js_sys::Reflect::get(&controller, &"cron".into())?
      .as_string()
      .unwrap_or_default();
    let routes: &[&str] = match cron.as_str() {
      "*/5 * * * *" => &[
        "requeue_stuck_publishing_tasks",
        "sweep_pending_emails",
        "sweep_pending_webhook_deliveries",
      ],
      "*/15 * * * *" => &["npm_tarball_enqueue"],
      "15 * * * *" => &["scrape_download_counts?intervalHrs=12"],
      "0 0 * * *" => &["clean_oauth_states"],
      "0 3 * * *" => &["clean_download_counts_4h"],
      "0 4 * * *" => &["anonymize_deleted_users", "clean_webhook_data"],
      cron => {
        return Err(JsValue::from_str(&format!("unknown cron {cron}")));
      }
    };
    shared::worker_spans::in_active_span(async {
      // One failing does not keep the other from running.
      let mut failed = Vec::new();
      for route in routes {
        let err = match run_task(route, None, 0).await {
          Ok(true) => continue,
          Ok(false) => anyhow::anyhow!("tasks/{route} was busy"),
          Err(err) => err,
        };
        tracing::error!("{err:#}");
        failed.push(err.to_string());
      }
      if failed.is_empty() {
        Ok(())
      } else {
        Err(JsValue::from_str(&failed.join("; ")))
      }
    })
    .await
  }
}
