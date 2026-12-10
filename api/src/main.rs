// Copyright 2024 the JSR authors. All rights reserved. MIT license.

#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod api;
mod auth;
mod config;
mod docs;
mod emails;
mod external;
mod iam;
#[cfg(not(target_arch = "wasm32"))]
mod jemalloc_profiling;
mod object_cache;
mod provenance;
#[cfg(test)]
mod router_tests;
mod sitemap;
mod source_links;
mod token;
mod util;

use crate::api::InboundTrustedAuthservId;
use crate::api::PostmarkWebhookPassword;
use crate::api::api_router;
use crate::config::Config;
use crate::emails::EmailQueue;
use crate::emails::EmailSender;
use crate::sitemap::packages_sitemap_handler;
use crate::sitemap::scopes_sitemap_handler;
use crate::sitemap::sitemap_index_handler;

use registry_api_tasks::tasks::AnalyticsEngineConfig;
use registry_api_tasks::tasks::NpmTarballBuildQueue;
use registry_api_tasks::tasks::tasks_router;
use shared::FallbackRegistryUrl;
use shared::NpmUrl;
use shared::PublishQueue;
use shared::RegistryUrl;
use shared::db::Database;
use shared::external::algolia::AlgoliaClient;
use shared::external::cloudflare::CachePurge;
use shared::external::cloudflare::Turnstile;
use shared::external::cloudflare::TurnstileClient;
use shared::gcp;
use shared::gcp::Queue;
use shared::router;
use shared::router::App;
use shared::router::Data;
use shared::s3;
use shared::s3::Buckets;
use shared::traced_router::TracedRouterService;
use shared::tracing::TracingExportTarget;
use shared::tracing::setup_tracing;

use anyhow::Context;
use axum::Router;
use axum::routing::get;
use axum::routing::post;
use clap::Parser;
#[cfg(not(target_arch = "wasm32"))]
use std::net::SocketAddr;
use std::time::Duration;
use url::Url;

pub struct MainRouterOptions {
  database: Database,
  buckets: Buckets,
  generate_ctx_cache: crate::docs::GenerateCtxCache,
  object_cache: crate::object_cache::ObjectCache,
  registry_metadata_cache: crate::api::RegistryMetadataCache,
  github_client: auth::github::Oauth2Client,
  gitlab_client: auth::gitlab::Oauth2Client,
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
  turnstile: Turnstile,
  postmark_webhook_password: PostmarkWebhookPassword,
  inbound_trusted_authserv_id: InboundTrustedAuthservId,
  expose_api: bool,
  expose_tasks: bool,
}

pub(crate) fn main_router(
  MainRouterOptions {
    database,
    buckets,
    generate_ctx_cache,
    object_cache,
    registry_metadata_cache,
    github_client,
    gitlab_client,
    algolia_client,
    license_store,
    email_sender,
    registry_url,
    npm_url,
    fallback_registry_url,
    publish_queue,
    npm_tarball_build_queue,
    email_queue,
    analytics_engine_config,
    cache_purge_client,
    turnstile,
    postmark_webhook_password,
    inbound_trusted_authserv_id,
    expose_api,
    expose_tasks,
  }: MainRouterOptions,
) -> App {
  let data = Data::default()
    .with(database)
    .with(buckets)
    .with(generate_ctx_cache)
    .with(object_cache)
    .with(registry_metadata_cache)
    .with(github_client)
    .with(gitlab_client)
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
    .with(turnstile)
    .with(postmark_webhook_password)
    .with(inbound_trusted_authserv_id)
    .with(shared::db::DependentCountCache::new());

  let router = Router::new();

  let router = if expose_api {
    router
      .nest("/api", api_router())
      .route("/sitemap.xml", get(sitemap_index_handler))
      .route("/sitemap-scopes.xml", get(scopes_sitemap_handler))
      .route("/sitemap-packages.xml", get(packages_sitemap_handler))
      // POST, not GET: the login form carries the Turnstile response token in
      // its body, which keeps it out of URLs, logs and `Referer` headers. It
      // also means a bare link to this route can no longer start a login flow,
      // so the captcha cannot be sidestepped by navigating straight here.
      .route("/login/{service}", post(auth::login_handler))
      .route(
        "/login/callback/{service}",
        get(auth::login_callback_handler),
      )
      .route("/logout", get(auth::logout_handler))
      .route(
        "/connect/{service}",
        get(util::full_auth(auth::connect_handler)),
      )
      .route(
        "/connect/callback/{service}",
        get(util::full_auth(auth::connect_callback_handler)),
      )
      .route(
        "/disconnect/{service}",
        get(util::full_auth(auth::disconnect_handler)),
      )
  } else {
    router
  };

  let router = if expose_tasks {
    router.nest("/tasks", tasks_router())
  } else {
    router
  };

  router::app(router, data)
}

/// Migrates the database and upserts the service account token.
async fn setup(
  database: &Database,
  service_account_token: Option<&str>,
) -> anyhow::Result<()> {
  database.migrate().await.context("database schema error")?;
  database
    .upsert_service_account_token(
      service_account_token
        .filter(|token| !token.is_empty())
        .map(token::hash),
    )
    .await
    .context("failed to upsert service account token")?;
  Ok(())
}

/// `registry_api setup`: runs [`setup`] and exits. Deploys run this once
/// before the new version serves, see `terraform/api_setup.tf`.
#[cfg(not(target_arch = "wasm32"))]
async fn setup_command() {
  let config = config::SetupConfig::parse_from(std::env::args().skip(1));
  let tls = match (
    config.db_client_cert,
    config.db_client_key,
    config.db_server_ca,
  ) {
    (Some(client_cert), Some(client_key), server_ca) => {
      Some(shared::db::DbTls {
        client_cert,
        client_key,
        server_ca,
      })
    }
    (_, _, Some(_)) => {
      eprintln!("DB_SERVER_CA requires DB_CLIENT_CERT and DB_CLIENT_KEY");
      std::process::exit(1);
    }
    _ => None,
  };
  let result = tokio::time::timeout(Duration::from_secs(600), async {
    let database =
      Database::connect(&config.database_url, 1, Duration::from_secs(15), tls)
        .await?;
    setup(&database, config.service_account_token.as_deref()).await
  })
  .await;
  match result {
    Ok(Ok(())) => println!("database setup succeeded"),
    Ok(Err(err)) => {
      use shared::db::MigrateError;
      match err.downcast_ref::<MigrateError>() {
        Some(MigrateError::Failed {
          version,
          description,
          source,
        }) => println!(
          "database setup failed at migration {version} ({description}), SQLSTATE {}",
          source.code().map_or("unknown", |code| code.code())
        ),
        Some(
          err @ (MigrateError::Missing(_)
          | MigrateError::Modified(_)
          | MigrateError::Dirty(_)),
        ) => println!("database setup failed: {err}"),
        _ => println!("database setup failed"),
      }
      eprintln!("database setup failed: {err:?}");
      std::process::exit(1);
    }
    Err(_) => {
      println!("database setup timed out");
      std::process::exit(1);
    }
  }
}

async fn build_router(
  config: Config,
  #[cfg(target_arch = "wasm32")] env: &::worker::Env,
) -> App {
  // Treat a present-but-empty OTLP_ENDPOINT as unset: clap parses an empty env
  // var as Some(""), which would otherwise build a schemeless endpoint and
  // panic the exporter at boot. Filtering here means empty == export disabled.
  let export_target = if let Some(endpoint) =
    config.otlp_endpoint.filter(|s| !s.trim().is_empty())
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
  setup_tracing("api", export_target, config.deployment_environment).await;

  let db_tls = match (config.db_client_cert, config.db_client_key) {
    (Some(client_cert), Some(client_key)) => Some(shared::db::DbTls {
      client_cert,
      client_key,
      server_ca: None,
    }),
    _ => None,
  };

  let database = Database::connect(
    &config.database_url,
    config.database_pool_size,
    Duration::from_secs(15),
    db_tls,
    #[cfg(target_arch = "wasm32")]
    env,
  )
  .await
  .unwrap();

  if config.setup {
    setup(&database, config.service_account_token.as_deref())
      .await
      .unwrap();
  }

  let s3_client = s3::S3Client::new(
    &config.s3_endpoint,
    config.s3_region,
    config.s3_access_key,
    config.s3_secret_key,
  )
  .unwrap();

  let gcp_client = gcp::Client::new(
    config.metadata_strategy,
    config.gcp_service_account_key.as_deref(),
  );
  let publishing_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(
      &s3_client,
      config.publishing_bucket,
      #[cfg(target_arch = "wasm32")]
      env,
    )
    .unwrap(),
  );
  let modules_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(
      &s3_client,
      config.modules_bucket,
      #[cfg(target_arch = "wasm32")]
      env,
    )
    .unwrap(),
  );
  let docs_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(
      &s3_client,
      config.docs_bucket,
      #[cfg(target_arch = "wasm32")]
      env,
    )
    .unwrap(),
  );
  let npm_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(
      &s3_client,
      config.npm_bucket,
      #[cfg(target_arch = "wasm32")]
      env,
    )
    .unwrap(),
  );
  let ticket_attachments_bucket = s3::BucketWithQueue::new(
    s3::Bucket::new(
      &s3_client,
      config.ticket_attachments_bucket,
      #[cfg(target_arch = "wasm32")]
      env,
    )
    .unwrap(),
  );
  let buckets = Buckets {
    publishing_bucket,
    modules_bucket,
    docs_bucket,
    npm_bucket,
    ticket_attachments_bucket,
  };

  let publish_queue = config
    .publish_queue_id
    .map(|id| Queue::new(gcp_client.clone(), id, None));

  let npm_tarball_build_queue = config
    .npm_tarball_build_queue_id
    .map(|id: String| Queue::new(gcp_client.clone(), id, None));

  let email_queue = config
    .email_queue_id
    .map(|id: String| Queue::new(gcp_client.clone(), id, None));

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

  let turnstile =
    Turnstile(config.turnstile_secret_key.map(TurnstileClient::new));

  let github_client = auth::github::Oauth2Client::new(
    &config.registry_url,
    config.github_client_id,
    config.github_client_secret,
  );

  let gitlab_client = auth::gitlab::Oauth2Client::new(
    &config.registry_url,
    config.gitlab_client_id,
    config.gitlab_client_secret,
  );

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

  let generate_ctx_cache = crate::docs::GenerateCtxCache::new();
  let object_cache = crate::object_cache::ObjectCache::new();
  let registry_metadata_cache = crate::api::RegistryMetadataCache::new();

  main_router(MainRouterOptions {
    database,
    buckets,
    generate_ctx_cache,
    object_cache,
    registry_metadata_cache,
    github_client,
    gitlab_client,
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
    turnstile,
    postmark_webhook_password: PostmarkWebhookPassword(
      config.postmark_webhook_password,
    ),
    inbound_trusted_authserv_id: InboundTrustedAuthservId(
      config.inbound_trusted_authserv_id,
    ),
    expose_api: config.api,
    expose_tasks: config.tasks,
  })
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::main]
async fn main() {
  dotenvy::from_filename(".env.local").ok();
  dotenvy::dotenv().ok();
  if std::env::args().nth(1).as_deref() == Some("setup") {
    return setup_command().await;
  }
  let config = Config::parse();
  println!("{config:?}");
  let port = config.port;

  let router = build_router(config).await;

  // Create a Service from the router above to handle incoming requests.
  let service = TracedRouterService::new(router, true);

  // The address on which the server will be listening.
  let addr = SocketAddr::from(([0, 0, 0, 0], port));
  let listener = tokio::net::TcpListener::bind(addr).await.unwrap();

  println!("App is running on: {}", addr);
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
  use axum::body::Body;
  use tower::ServiceExt;
  use wasm_bindgen::prelude::*;
  // Keeps the crate linked: its start function installs the panic hook that
  // reports a panic to the runtime.
  use ::worker as _;

  fn env_into_process(env: &JsValue) {
    let Ok(entries) =
      js_sys::Object::entries(&js_sys::Object::from(env.clone()))
        .dyn_into::<js_sys::Array>()
    else {
      return;
    };
    for entry in entries.iter() {
      let pair = js_sys::Array::from(&entry);
      if let (Some(k), Some(v)) =
        (pair.get(0).as_string(), pair.get(1).as_string())
      {
        // SAFETY: single-threaded emscripten worker; no other threads race here.
        unsafe { std::env::set_var(k, v) };
      }
    }
  }

  async fn to_hyper_request(
    req: web_sys::Request,
  ) -> Result<hyper::Request<Body>, JsValue> {
    let method = hyper::Method::from_bytes(req.method().as_bytes())
      .map_err(|e| JsValue::from_str(&format!("bad method: {e}")))?;
    let uri: hyper::Uri = req
      .url()
      .parse()
      .map_err(|e| JsValue::from_str(&format!("bad uri: {e}")))?;
    let mut builder = hyper::Request::builder().method(method).uri(uri);

    let headers = req.headers();
    if let Some(iter) = js_sys::try_iter(&headers)? {
      for entry in iter {
        let pair = js_sys::Array::from(&entry?);
        if let (Some(k), Some(v)) =
          (pair.get(0).as_string(), pair.get(1).as_string())
        {
          builder = builder.header(k, v);
        }
      }
    }

    let body = match req.body() {
      Some(stream) => Body::from_stream(shared::worker_js::body_stream(stream)),
      None => Body::empty(),
    };
    builder
      .body(body)
      .map_err(|e| JsValue::from_str(&format!("build request: {e}")))
  }

  async fn to_web_response(
    resp: hyper::Response<Body>,
  ) -> Result<web_sys::Response, JsValue> {
    let (mut parts, body) = resp.into_parts();

    let headers = web_sys::Headers::new()?;
    for (k, v) in parts.headers.iter() {
      if let Ok(v) = v.to_str() {
        headers.append(k.as_str(), v)?;
      }
    }

    let init = web_sys::ResponseInit::new();
    init.set_status(parts.status.as_u16());
    init.set_headers(&headers);

    if matches!(parts.status.as_u16(), 101 | 204 | 205 | 304) {
      return web_sys::Response::new_with_opt_str_and_init(None, &init);
    }

    if let Some(stream) = parts
      .extensions
      .remove::<shared::worker_js::ResponseStream>()
    {
      return web_sys::Response::new_with_opt_readable_stream_and_init(
        Some(&stream.0.0),
        &init,
      );
    }

    let bytes = axum::body::to_bytes(body, usize::MAX)
      .await
      .map_err(|e| JsValue::from_str(&format!("read response body: {e}")))?;

    // Copy the body into JS memory: a `&mut [u8]` is passed as a view into
    // wasm memory, which the runtime reads only after this function has
    // returned and the buffer has been freed and reused.
    let body = js_sys::Uint8Array::from(bytes.as_ref());
    web_sys::Response::new_with_opt_buffer_source_and_init(Some(&body), &init)
  }

  #[wasm_bindgen(experimental_tokio = "isolated")]
  pub async fn fetch(
    request: web_sys::Request,
    env: JsValue,
    _ctx: JsValue,
  ) -> Result<web_sys::Response, JsValue> {
    // Each request runs on its own tokio runtime, so nothing (the DB connection
    // included) can be reused across requests.
    env_into_process(&env);
    let env: ::worker::Env = env.unchecked_into();
    if let Some(url) = shared::worker_js::hyperdrive_database_url(&env) {
      // SAFETY: single-threaded emscripten worker; no other threads race here.
      unsafe { std::env::set_var("DATABASE_URL", url) };
    }
    let config = Config::try_parse_from([
      "registry_api",
      "--api",
      "--tasks=false",
      "--setup=false",
    ])
    .map_err(|e| JsValue::from_str(&format!("config: {e}")))?;
    // Keeps the invocation's span active on every poll: the spans the request
    // starts are parented under whichever span is active.
    ::worker::observability::in_current_span(
      shared::worker_js::with_background(async {
        let app = build_router(config, &env).await;
        let hyper_req = to_hyper_request(request).await?;
        let Ok(hyper_resp) =
          TracedRouterService::new(app, true).oneshot(hyper_req).await;
        to_web_response(hyper_resp).await
      }),
    )
    .await
  }
}
