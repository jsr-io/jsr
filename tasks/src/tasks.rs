// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use axum::Router;
use axum::body::Body;
use axum::routing::post;
use base64::Engine;
use bytes::Bytes;
use chrono::Duration;
use chrono::Utc;
use deno_semver::StackString;
use deno_semver::VersionReq;
use deno_semver::package::PackageReq;
use deno_semver::package::PackageReqReference;
use deno_semver::package::PackageSubPath;
use futures::StreamExt;
use futures::stream;
use hyper::Request;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use shared::router::RequestExt;
use std::collections::HashMap;
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::Arc;
use tracing::Span;
use tracing::error;
use tracing::field;
use tracing::instrument;
use url::Url;

use crate::analysis::PackageAnalysisData;
use crate::analysis::RebuildNpmTarballData;
use crate::analysis::analyze_package;
use crate::analysis::rebuild_npm_tarball;
use crate::errors::*;
use shared::npm::generate_npm_version_manifest;

use shared::NpmUrl;
use shared::PublishQueue;
use shared::RegistryUrl;
use shared::db::ABANDON_PUBLISHING_TASK_SECS;
use shared::db::Database;
use shared::db::MAX_NPM_TARBALL_BUILD_ATTEMPTS;
use shared::db::MAX_PUBLISHING_TASK_CRASHES;
use shared::db::STALE_PUBLISHING_TASK_SECS;
use shared::emails;
use shared::emails::EmailQueue;
use shared::emails::EmailSender;
use shared::emails::SendEmailTask;
use shared::errors::SharedError;
use shared::external::cloudflare;
use shared::external::cloudflare::CachePurge;
use shared::ids::PackageName;
use shared::ids::PackagePath;
use shared::ids::ScopeName;
use shared::ids::Version;
use shared::models::DownloadKind;
use shared::models::NewNpmTarball;
use shared::models::NpmBinEntries;
use shared::models::NpmTarball;
use shared::models::PackageVersionMeta;
use shared::models::VersionDownloadCount;
use shared::npm::FIRST_NPM_LAYOUT_TARBALL_REVISION;
use shared::npm::NPM_TARBALL_REVISION;
use shared::queue::Queue;
use shared::s3::Buckets;
use shared::s3::CACHE_CONTROL_IMMUTABLE;
use shared::s3::CACHE_CONTROL_MANIFEST;
use shared::s3::S3UploadOptions;
use shared::s3::UploadTaskBody;
use shared::s3_paths;
use shared::util;
use shared::util::decode_json;

pub struct NpmTarballBuildQueue(pub Option<Queue>);
pub struct AnalyticsEngineConfig(
  pub  Option<(
    cloudflare::AnalyticsEngineClient,
    /* dataset name */ String,
  )>,
);

/// The tasks as routes. The worker's `queue` and `scheduled` handlers run them
/// through its own `fetch` handler (see `main.rs`).
pub fn tasks_router() -> Router {
  Router::new()
    .route(
      "/publish",
      post(util::json(crate::publish::publish_handler)),
    )
    .route(
      "/npm_tarball_build",
      post(util::json(async |mut req: Request<Body>| {
        let job = decode_json(&mut req).await?;
        npm_tarball_build(
          job,
          req.data::<Database>().unwrap(),
          req.data::<Buckets>().unwrap().clone(),
          req.data::<RegistryUrl>().unwrap().0.clone(),
          req.data::<NpmUrl>().unwrap().0.clone(),
          req.data::<CachePurge>().unwrap().clone(),
        )
        .await
      })),
    )
    .route(
      "/npm_tarball_enqueue",
      post(util::json(async |req: Request<Body>| {
        npm_tarball_enqueue(
          req.data::<Database>().unwrap(),
          req.data::<NpmTarballBuildQueue>().unwrap().0.as_ref(),
        )
        .await
      })),
    )
    .route(
      "/npm_tarball_reconcile_enqueue",
      post(util::json(async |mut req: Request<Body>| {
        let page = decode_json(&mut req).await?;
        npm_tarball_reconcile_enqueue(
          page,
          req.data::<Database>().unwrap(),
          req.data::<Buckets>().unwrap(),
          &req.data::<NpmUrl>().unwrap().0,
          req.data::<CachePurge>().unwrap(),
          req.data::<NpmTarballBuildQueue>().unwrap().0.as_ref(),
        )
        .await
      })),
    )
    .route(
      "/npm_tarball_reconcile",
      post(util::json(async |mut req: Request<Body>| {
        let page = decode_json(&mut req).await?;
        npm_tarball_reconcile(
          page,
          req.data::<Database>().unwrap(),
          req.data::<Buckets>().unwrap(),
          &req.data::<NpmUrl>().unwrap().0,
          req.data::<CachePurge>().unwrap(),
        )
        .await
      })),
    )
    .route(
      "/scrape_download_counts",
      post(util::json(async |req: Request<Body>| {
        let time_window = req
          .query("intervalHrs")
          .ok_or_else(|| SharedError::MalformedRequest {
            msg: "intervalHrs query param is required".into(),
          })?
          .parse()
          .map_err(|_| SharedError::MalformedRequest {
            msg: "intervalHrs query param must be an integer".into(),
          })?;
        scrape_download_counts(
          req.data::<Database>().unwrap(),
          req.data::<AnalyticsEngineConfig>().unwrap(),
          time_window,
        )
        .await
      })),
    )
    .route(
      "/clean_oauth_states",
      post(util::json(async |req: Request<Body>| {
        clean_oauth_states(req.data::<Database>().unwrap()).await
      })),
    )
    .route(
      "/send_email",
      post(util::json(async |mut req: Request<Body>| {
        let task = decode_json(&mut req).await?;
        send_email(
          task,
          req.data::<Database>().unwrap(),
          req.data::<Option<EmailSender>>().unwrap().as_ref(),
        )
        .await
      })),
    )
    .route(
      "/sweep_pending_emails",
      post(util::json(async |req: Request<Body>| {
        sweep_pending_emails(
          req.data::<Database>().unwrap(),
          req.data::<Option<EmailSender>>().unwrap().as_ref(),
          req.data::<EmailQueue>().unwrap().0.as_ref(),
        )
        .await
      })),
    )
    .route(
      "/clean_download_counts_4h",
      post(util::json(async |req: Request<Body>| {
        clean_download_counts_4h(req.data::<Database>().unwrap()).await
      })),
    )
    .route(
      "/requeue_stuck_publishing_tasks",
      post(util::json(async |req: Request<Body>| {
        requeue_stuck_publishing_tasks(
          req.data::<Database>().unwrap(),
          req.data::<PublishQueue>().unwrap().0.as_ref(),
        )
        .await
      })),
    )
    .route(
      "/recompute_version_meta",
      post(util::json(recompute_version_meta_handler)),
    )
    .route(
      "/anonymize_deleted_users",
      post(util::json(async |req: Request<Body>| {
        anonymize_deleted_users(req.data::<Database>().unwrap()).await
      })),
    )
}

#[derive(Debug, Deserialize)]
struct RecomputeVersionMetaJob {
  scope: ScopeName,
  name: PackageName,
  version: Version,
}

/// Re-runs the publish analysis over a published version's stored files and
/// returns the recomputed meta, or the analysis error message when the
/// analysis rejects the package. Called by the api's admin "recompute meta"
/// endpoint.
#[instrument(
  name = "POST /recompute_version_meta",
  skip(req),
  err,
  fields(job)
)]
pub async fn recompute_version_meta_handler(
  mut req: Request<Body>,
) -> TaskResult<Result<PackageVersionMeta, String>> {
  let job: RecomputeVersionMetaJob = decode_json(&mut req).await?;
  Span::current().record("job", field::debug(&job));

  let db = req.data::<Database>().unwrap().clone();
  let buckets = req.data::<Buckets>().unwrap().clone();
  let registry_url = req.data::<RegistryUrl>().unwrap().0.clone();

  let package_version = db
    .get_package_version(&job.scope, &job.name, &job.version)
    .await?
    .ok_or(SharedError::PackageVersionNotFound)?;

  let mut files = HashMap::new();
  for file in db
    .list_package_files(&job.scope, &job.name, &job.version)
    .await?
  {
    let s3_path =
      s3_paths::file_path(&job.scope, &job.name, &job.version, &file.path);
    let bytes = buckets
      .modules_bucket
      .download(s3_path.into())
      .await?
      .ok_or_else(|| {
        error!(
          "module file '{}' of @{}/{}@{} is missing from the modules bucket",
          file.path, job.scope, job.name, job.version
        );
        SharedError::InternalServerError
      })?;
    files.insert(file.path, Arc::<[u8]>::from(&bytes[..]));
  }

  // the config file path is only used in analysis error messages; the
  // exports driving the analysis come from the database
  let config_file = ["/jsr.json", "/jsr.jsonc", "/deno.json", "/deno.jsonc"]
    .into_iter()
    .map(|path| PackagePath::new(path.to_string()).unwrap())
    .find(|path| files.contains_key(path))
    .unwrap_or_else(|| PackagePath::new("/jsr.json".to_string()).unwrap());

  let span = Span::current();
  let output = shared::util::spawn_blocking(move || {
    analyze_package(
      span,
      registry_url,
      job.scope,
      job.name,
      job.version,
      config_file,
      PackageAnalysisData {
        exports: package_version.exports,
        files,
      },
    )
  })
  .await
  .map_err(|join_error| {
    error!("analysis task panicked: {join_error:?}");
    SharedError::InternalServerError
  })?;

  Ok(
    output
      .map(|output| output.meta)
      .map_err(|analysis_error| analysis_error.to_string()),
  )
}

/// Re-drive publishing tasks that got stranded in a non-terminal state.
///
/// This is the self-healing counterpart to the manual admin requeue endpoint.
/// A queue worker that dies mid-publish (Cloud Run timeout, cancelled CI run,
/// transient S3/Cloudflare error after the version row was committed) can
/// leave a task stuck in `processing` or `processed`. Such a task never
/// finishes regenerating the package-level `meta.json`, so the published
/// version stays invisible to Deno's resolver, and the version cannot be
/// re-published because of the `status != 'failure'` guard in
/// `create_publishing_task`. A publish request that dies before enqueueing its
/// task leaves it stuck in `pending` with the same effect. The queue retries
/// a task at most a minute apart and a worker run is capped at 10 minutes, so
/// a task that has not changed for `STALE_PUBLISHING_TASK_SECS` is not in
/// flight. This task, run periodically, finds those tasks and pushes them
/// back through the publish queue, which runs `publish_task`'s state machine to completion.
#[instrument(name = "tasks::requeue_stuck_publishing_tasks", skip_all, err)]
pub async fn requeue_stuck_publishing_tasks(
  db: &Database,
  queue: Option<&Queue>,
) -> TaskResult<()> {
  let queue = queue.ok_or(SharedError::InternalServerError)?;

  let stale = db
    .claim_stale_publishing_tasks(
      STALE_PUBLISHING_TASK_SECS,
      ABANDON_PUBLISHING_TASK_SECS,
      MAX_PUBLISHING_TASK_CRASHES,
    )
    .await?;

  for id in &stale.abandoned {
    error!("abandoned stuck publishing task {id}");
  }

  for id in &stale.crashed {
    error!(
      "failed publishing task {id} after it repeatedly crashed the worker"
    );
  }

  for id in stale.claimed {
    let body = serde_json::to_vec(&id)?;
    queue.send(body.into()).await?;
  }

  Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NpmTarballBuildJob {
  pub scope: ScopeName,
  pub name: PackageName,
  pub version: Version,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NpmTarballReconcilePage {
  pub after: Option<(ScopeName, PackageName)>,
  pub through: Option<(ScopeName, PackageName)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NpmTarballQueueMessage {
  Build(NpmTarballBuildJob),
  Reconcile { reconcile: NpmTarballReconcilePage },
}

#[instrument(
  name = "tasks::npm_tarball_build",
  skip(db, buckets, registry_url, npm_url, cache_purge),
  err
)]
pub async fn npm_tarball_build(
  job: NpmTarballBuildJob,
  db: &Database,
  buckets: Buckets,
  registry_url: Url,
  npm_url: Url,
  cache_purge: CachePurge,
) -> TaskResult<()> {
  let is_already_built = !db
    .list_npm_tarballs_for_version(&job.scope, &job.name, &job.version)
    .await?
    .is_empty();
  if is_already_built {
    let purge_urls = shared::s3_paths::npm_tarball_purge_urls(
      &npm_url,
      &job.scope,
      &job.name,
      &job.version,
      NPM_TARBALL_REVISION,
    );
    upload_npm_version_manifest(
      db,
      &buckets,
      &npm_url,
      &cache_purge,
      &job.scope,
      &job.name,
      purge_urls,
    )
    .await?;
    db.clear_npm_tarball_build_attempts(
      &job.scope,
      &job.name,
      &job.version,
      NPM_TARBALL_REVISION as i32,
    )
    .await?;
    return Ok(());
  }

  let attempts = db
    .record_npm_tarball_build_attempt(
      &job.scope,
      &job.name,
      &job.version,
      NPM_TARBALL_REVISION as i32,
    )
    .await?;
  if attempts > MAX_NPM_TARBALL_BUILD_ATTEMPTS {
    if attempts == MAX_NPM_TARBALL_BUILD_ATTEMPTS + 1 {
      error!(
        "npm tarball build for @{}/{}@{} kept crashing the worker, giving up",
        job.scope, job.name, job.version
      );
    }
    return Ok(());
  }

  let err = match build_npm_tarball(
    &job,
    db,
    buckets,
    registry_url,
    npm_url,
    cache_purge,
  )
  .await
  {
    Ok(BuildOutcome::Built) => {
      if let Err(err) = db
        .clear_npm_tarball_build_attempts(
          &job.scope,
          &job.name,
          &job.version,
          NPM_TARBALL_REVISION as i32,
        )
        .await
      {
        error!("clearing npm tarball build attempts: {}", err);
      }
      return Ok(());
    }
    Ok(BuildOutcome::Unbuildable(err)) => {
      tracing::warn!(
        "npm tarball for @{}/{}@{} can't be built, giving up: {}",
        job.scope,
        job.name,
        job.version,
        err
      );
      db.exhaust_npm_tarball_build_attempts(
        &job.scope,
        &job.name,
        &job.version,
        NPM_TARBALL_REVISION as i32,
      )
      .await?;
      return Ok(());
    }
    Err(err) => err,
  };

  if attempts >= MAX_NPM_TARBALL_BUILD_ATTEMPTS {
    error!(
      "npm tarball build for @{}/{}@{} failed after {} attempts, giving up: {}",
      job.scope, job.name, job.version, attempts, err
    );
    return Ok(());
  }
  Err(err)
}

enum BuildOutcome {
  Built,
  Unbuildable(anyhow::Error),
}

fn is_unbuildable(err: &anyhow::Error) -> bool {
  matches!(
    err
      .downcast_ref::<deno_graph::ModuleGraphError>()
      .and_then(|err| err.as_module_error_kind()),
    Some(deno_graph::ModuleErrorKind::Parse { .. })
  )
}

async fn build_npm_tarball(
  job: &NpmTarballBuildJob,
  db: &Database,
  buckets: Buckets,
  registry_url: Url,
  npm_url: Url,
  cache_purge: CachePurge,
) -> TaskResult<BuildOutcome> {
  let version = db
    .get_package_version(&job.scope, &job.name, &job.version)
    .await?
    .ok_or(SharedError::PackageVersionNotFound)?;
  let dependencies = db
    .list_package_version_dependencies(&job.scope, &job.name, &job.version)
    .await?;
  let files: HashSet<_> = db
    .list_package_files(&job.scope, &job.name, &job.version)
    .await?
    .into_iter()
    .map(|f| f.path)
    .collect();

  let dependencies = dependencies
    .into_iter()
    .map(|dep| {
      let sub_path = if dep.dependency_path.is_empty() {
        None
      } else {
        Some(PackageSubPath::from_string(dep.dependency_path))
      };
      let version_req =
        VersionReq::parse_from_specifier(&dep.dependency_constraint).unwrap();
      let req = PackageReq {
        name: StackString::from_string(dep.dependency_name),
        version_req,
      };
      (dep.dependency_kind, PackageReqReference { req, sub_path })
    })
    .collect();

  let span = Span::current();
  let data = RebuildNpmTarballData {
    files,
    scope: version.scope,
    name: version.name,
    version: version.version,
    dependencies,
    exports: version.exports,
  };
  let modules_bucket = buckets.modules_bucket.clone();
  let npm_tarball = match shared::util::spawn_blocking(|| {
    rebuild_npm_tarball(span, registry_url, modules_bucket, data)
  })
  .await
  .unwrap()
  {
    Ok(npm_tarball) => npm_tarball,
    Err(err) if is_unbuildable(&err) => {
      return Ok(BuildOutcome::Unbuildable(err));
    }
    Err(err) => return Err(err.into()),
  };

  let new_npm_tarball = NewNpmTarball {
    scope: &job.scope,
    name: &job.name,
    version: &job.version,
    revision: NPM_TARBALL_REVISION as i32,
    size: npm_tarball.tarball.len() as i32,
    sha1: &npm_tarball.sha1,
    sha512: &npm_tarball.sha512,
    bin: &NpmBinEntries(npm_tarball.bin.clone()),
  };

  let npm_tarball_path = s3_paths::npm_tarball_path(
    &job.scope,
    &job.name,
    &job.version,
    NPM_TARBALL_REVISION,
  );
  buckets
    .npm_bucket
    .upload(
      npm_tarball_path.into(),
      UploadTaskBody::Bytes(Bytes::from(npm_tarball.tarball)),
      S3UploadOptions {
        content_type: Some("application/octet-stream".into()),
        cache_control: Some(CACHE_CONTROL_IMMUTABLE.into()),
        gzip_encoded: false,
      },
    )
    .await?;

  db.create_npm_tarball(new_npm_tarball).await?;

  let purge_urls = shared::s3_paths::npm_tarball_purge_urls(
    &npm_url,
    &job.scope,
    &job.name,
    &job.version,
    NPM_TARBALL_REVISION,
  );
  upload_npm_version_manifest(
    db,
    &buckets,
    &npm_url,
    &cache_purge,
    &job.scope,
    &job.name,
    purge_urls,
  )
  .await?;

  Ok(BuildOutcome::Built)
}

async fn upload_npm_version_manifest(
  db: &Database,
  buckets: &Buckets,
  npm_url: &Url,
  cache_purge: &CachePurge,
  scope: &ScopeName,
  name: &PackageName,
  mut purge_urls: Vec<String>,
) -> TaskResult<()> {
  write_npm_version_manifest(db, buckets, npm_url, scope, name).await?;
  purge_urls.extend(shared::s3_paths::npm_version_manifest_purge_urls(
    npm_url, scope, name,
  ));
  cache_purge.purge(purge_urls).await;
  Ok(())
}

async fn write_npm_version_manifest(
  db: &Database,
  buckets: &Buckets,
  npm_url: &Url,
  scope: &ScopeName,
  name: &PackageName,
) -> TaskResult<()> {
  let npm_version_manifest =
    generate_npm_version_manifest(db, npm_url, scope, name).await?;
  let content = serde_json::to_vec_pretty(&npm_version_manifest)?;
  buckets
    .npm_bucket
    .upload(
      shared::s3_paths::npm_version_manifest_path(scope, name).into(),
      UploadTaskBody::Bytes(content.into()),
      S3UploadOptions {
        content_type: Some("application/json".into()),
        cache_control: Some(CACHE_CONTROL_MANIFEST.into()),
        gzip_encoded: false,
      },
    )
    .await?;
  Ok(())
}

const NPM_TARBALL_BUILD_ENQUEUE_PARALLELISM: usize = 32;

/// Finds missing npm tarballs and queues them to be built.
#[instrument(name = "tasks::npm_tarball_enqueue", skip_all, err)]
pub async fn npm_tarball_enqueue(
  db: &Database,
  queue: Option<&Queue>,
) -> TaskResult<()> {
  let queue = queue.ok_or(SharedError::InternalServerError)?;

  let missing_tarballs = db
    .list_missing_npm_tarballs(NPM_TARBALL_REVISION as i32)
    .await?;

  let mut futs = stream::iter(missing_tarballs)
    .map(|missing_tarball| {
      let job = NpmTarballBuildJob {
        scope: missing_tarball.0,
        name: missing_tarball.1,
        version: missing_tarball.2,
      };
      let body = serde_json::to_vec(&job).unwrap();
      queue.send(body.into())
    })
    .buffer_unordered(NPM_TARBALL_BUILD_ENQUEUE_PARALLELISM);

  while let Some(result) = futs.next().await {
    result?;
  }

  Ok(())
}

const NPM_TARBALL_RECONCILE_ROWS_PER_PAGE: i64 = 500;
const NPM_TARBALL_RECONCILE_PAGE_INTERVAL_SECS: u32 = 2;
const MAX_QUEUE_DELAY_SECS: u32 = 12 * 60 * 60;
const CACHE_PURGE_BATCH_SIZE: usize = 30;

#[instrument(name = "tasks::npm_tarball_reconcile_enqueue", skip_all, err)]
pub async fn npm_tarball_reconcile_enqueue(
  range: NpmTarballReconcilePage,
  db: &Database,
  buckets: &Buckets,
  npm_url: &Url,
  cache_purge: &CachePurge,
  queue: Option<&Queue>,
) -> TaskResult<usize> {
  fn as_ref(
    key: &Option<(ScopeName, PackageName)>,
  ) -> Option<(&ScopeName, &PackageName)> {
    key.as_ref().map(|(scope, name)| (scope, name))
  }
  let boundaries = db
    .list_npm_tarball_reconcile_boundaries(
      as_ref(&range.after),
      as_ref(&range.through),
      NPM_TARBALL_RECONCILE_ROWS_PER_PAGE,
    )
    .await?;
  let mut pages = vec![];
  let mut after = range.after;
  for boundary in boundaries {
    pages.push(NpmTarballReconcilePage {
      after: after.replace(boundary.clone()),
      through: Some(boundary),
    });
  }
  pages.push(NpmTarballReconcilePage {
    after,
    through: range.through,
  });
  let count = pages.len();

  let Some(queue) = queue else {
    let mut failed = 0;
    for page in pages {
      if let Err(err) =
        npm_tarball_reconcile(page, db, buckets, npm_url, cache_purge).await
      {
        error!("npm tarball reconcile page failed: {}", err);
        failed += 1;
      }
    }
    if failed > 0 {
      return Err(
        anyhow::anyhow!("{failed} npm tarball reconcile pages failed").into(),
      );
    }
    return Ok(count);
  };

  for (i, page) in pages.into_iter().enumerate() {
    let message = NpmTarballQueueMessage::Reconcile { reconcile: page };
    let delay = (i as u32)
      .saturating_mul(NPM_TARBALL_RECONCILE_PAGE_INTERVAL_SECS)
      .min(MAX_QUEUE_DELAY_SECS);
    queue
      .send_delayed(serde_json::to_vec(&message)?.into(), delay)
      .await?;
  }
  Ok(count)
}

#[instrument(name = "tasks::npm_tarball_reconcile", skip_all, err)]
pub async fn npm_tarball_reconcile(
  page: NpmTarballReconcilePage,
  db: &Database,
  buckets: &Buckets,
  npm_url: &Url,
  cache_purge: &CachePurge,
) -> TaskResult<()> {
  let packages = db
    .list_packages_with_npm_tarballs(
      page.after.as_ref().map(|(scope, name)| (scope, name)),
      page.through.as_ref().map(|(scope, name)| (scope, name)),
    )
    .await?;

  let mut failed = 0;
  let mut purge_urls = vec![];
  let mut copies = vec![];
  for (scope, name) in &packages {
    match reconcile_npm_package(
      db,
      buckets,
      npm_url,
      scope,
      name,
      &mut purge_urls,
      &mut copies,
    )
    .await
    {
      Ok(failed_versions) => failed += failed_versions,
      Err(err) => {
        error!("reconciling npm tarballs of @{}/{}: {}", scope, name, err);
        failed += 1;
      }
    }
  }
  for copy in &copies {
    if let Err(err) =
      copy_legacy_npm_tarball(buckets, npm_url, cache_purge, copy).await
    {
      error!(
        "copying npm tarball of @{}/{}@{}: {}",
        copy.scope, copy.name, copy.version, err
      );
      failed += 1;
    }
  }
  for urls in purge_urls.chunks(CACHE_PURGE_BATCH_SIZE) {
    cache_purge.purge(urls.to_vec()).await;
  }

  if failed > 0 {
    return Err(
      anyhow::anyhow!("{failed} npm tarball reconcile steps failed").into(),
    );
  }
  Ok(())
}

struct LegacyNpmTarballCopy {
  scope: ScopeName,
  name: PackageName,
  version: Version,
  revision: i32,
  sha512: String,
}

async fn reconcile_npm_package(
  db: &Database,
  buckets: &Buckets,
  npm_url: &Url,
  scope: &ScopeName,
  name: &PackageName,
  purge_urls: &mut Vec<String>,
  copies: &mut Vec<LegacyNpmTarballCopy>,
) -> TaskResult<usize> {
  let tarballs = db.list_npm_tarballs_for_package(scope, name).await?;
  let mut by_version = HashMap::<&Version, Vec<&NpmTarball>>::new();
  for tarball in &tarballs {
    by_version
      .entry(&tarball.version)
      .or_default()
      .push(tarball);
  }

  let mut failed = 0;
  for (version, rows) in by_version {
    let is_legacy = |t: &&&NpmTarball| {
      (t.revision as u32) < FIRST_NPM_LAYOUT_TARBALL_REVISION
    };
    let legacy = rows.iter().filter(is_legacy).max_by_key(|t| t.revision);
    let current = rows
      .iter()
      .filter(|t| !is_legacy(t))
      .max_by_key(|t| t.revision);
    match (legacy, current) {
      (Some(legacy), None) => copies.push(LegacyNpmTarballCopy {
        scope: scope.clone(),
        name: name.clone(),
        version: version.clone(),
        revision: legacy.revision,
        sha512: legacy.sha512.clone(),
      }),
      (None, Some(current)) => {
        purge_urls.extend(s3_paths::npm_tarball_purge_urls(
          npm_url,
          scope,
          name,
          version,
          FIRST_NPM_LAYOUT_TARBALL_REVISION,
        ));
        if let Err(err) = repair_npm_tarball_row(db, buckets, current).await {
          error!(
            "checking npm tarball of @{}/{}@{}: {}",
            scope, name, version, err
          );
          failed += 1;
        }
      }
      (Some(_), Some(_)) | (None, None) => {}
    }
  }

  write_npm_version_manifest(db, buckets, npm_url, scope, name).await?;
  Ok(failed)
}

async fn repair_npm_tarball_row(
  db: &Database,
  buckets: &Buckets,
  current: &NpmTarball,
) -> Result<(), anyhow::Error> {
  let NpmTarball {
    scope,
    name,
    version,
    ..
  } = current;
  let path = s3_paths::npm_tarball_path(
    scope,
    name,
    version,
    FIRST_NPM_LAYOUT_TARBALL_REVISION,
  );
  let Some(bytes) = buckets.npm_bucket.download(path.into()).await? else {
    error!(
      "npm tarball of @{}/{}@{} is missing from the npm layout path",
      scope, name, version
    );
    return Ok(());
  };
  let sha512 = sha512_base64(&bytes);
  if sha512 == current.sha512 {
    return Ok(());
  }
  let (revision, bin) = match npm_tarball_package_json_fields(&bytes) {
    Ok(fields) => fields,
    Err(err) => {
      error!(
        "npm tarball of @{}/{}@{} doesn't match its row and can't be read: {}",
        scope, name, version, err
      );
      return Ok(());
    }
  };
  let revision = revision.unwrap_or(current.revision).max(current.revision);
  tracing::warn!(
    "npm tarball of @{}/{}@{} doesn't match its row, recording revision {}",
    scope,
    name,
    version,
    revision
  );
  db.upsert_npm_tarball(NewNpmTarball {
    scope,
    name,
    version,
    revision,
    size: bytes.len() as i32,
    sha1: &format!("{:X}", sha1::Sha1::digest(&bytes)),
    sha512: &sha512,
    bin: &bin,
  })
  .await?;
  Ok(())
}

async fn copy_legacy_npm_tarball(
  buckets: &Buckets,
  npm_url: &Url,
  cache_purge: &CachePurge,
  copy: &LegacyNpmTarballCopy,
) -> Result<(), anyhow::Error> {
  let LegacyNpmTarballCopy {
    scope,
    name,
    version,
    revision,
    sha512,
  } = copy;
  let npm_path: Arc<str> = s3_paths::npm_tarball_path(
    scope,
    name,
    version,
    FIRST_NPM_LAYOUT_TARBALL_REVISION,
  )
  .into();
  let existing = buckets
    .npm_bucket
    .download(npm_path.clone())
    .await?
    .map(|bytes| sha512_base64(&bytes));
  if existing.as_ref() == Some(sha512) {
    return Ok(());
  }
  let legacy_path =
    s3_paths::npm_tarball_path(scope, name, version, *revision as u32);
  let Some(bytes) = buckets.npm_bucket.download(legacy_path.into()).await?
  else {
    error!(
      "npm tarball revision {} of @{}/{}@{} is missing",
      revision, scope, name, version
    );
    return Ok(());
  };
  if &sha512_base64(&bytes) != sha512 {
    error!(
      "npm tarball revision {} of @{}/{}@{} doesn't match its hash",
      revision, scope, name, version
    );
    return Ok(());
  }
  buckets
    .npm_bucket
    .upload(
      npm_path,
      UploadTaskBody::Bytes(bytes),
      S3UploadOptions {
        content_type: Some("application/octet-stream".into()),
        cache_control: Some(CACHE_CONTROL_IMMUTABLE.into()),
        gzip_encoded: false,
      },
    )
    .await?;
  if existing.is_some() {
    cache_purge
      .purge(s3_paths::npm_tarball_purge_urls(
        npm_url,
        scope,
        name,
        version,
        FIRST_NPM_LAYOUT_TARBALL_REVISION,
      ))
      .await;
  }
  Ok(())
}

fn sha512_base64(bytes: &[u8]) -> String {
  base64::prelude::BASE64_STANDARD.encode(sha2::Sha512::digest(bytes))
}

fn npm_tarball_package_json_fields(
  tarball: &[u8],
) -> Result<(Option<i32>, NpmBinEntries), anyhow::Error> {
  let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tarball));
  for entry in archive.entries()? {
    let mut entry = entry?;
    if entry.path()?.as_ref() != std::path::Path::new("package/package.json") {
      continue;
    }
    let package_json: serde_json::Value = serde_json::from_reader(&mut entry)?;
    let revision = package_json["_jsr_revision"]
      .as_i64()
      .and_then(|r| i32::try_from(r).ok());
    let bin = serde_json::from_value(
      package_json.get("bin").cloned().unwrap_or_default(),
    )
    .unwrap_or_default();
    return Ok((revision, bin));
  }
  anyhow::bail!("npm tarball has no package/package.json")
}

/// Records the downloads of the last `time_window` hours from Analytics
/// Engine.
#[instrument(
  name = "tasks::scrape_download_counts",
  skip(db, analytics_engine),
  err
)]
pub async fn scrape_download_counts(
  db: &Database,
  analytics_engine: &AnalyticsEngineConfig,
  time_window: i64,
) -> TaskResult<()> {
  if let Some((analytics_client, dataset_name)) = analytics_engine.0.as_ref() {
    let jsr_downloads = analytics_client
      .query_downloads(format!(
        r#"
SELECT
  toStartOfInterval(timestamp, INTERVAL '4' HOUR) as time_bucket,
  blob2 as scope,
  blob3 as package,
  blob4 as ver,
  intDiv(sum(_sample_interval), 1) as count
FROM
  '{dataset_name}'
WHERE
  timestamp >= NOW() - INTERVAL '{time_window}' HOUR
  AND blob1 = 'jsr'
GROUP BY
  time_bucket,
  scope,
  package,
  ver
ORDER BY
  time_bucket DESC
      "#
      ))
      .await
      .map_err(|e| {
        error!("Failed to query JSR downloads from Analytics Engine: {}", e);
        SharedError::InternalServerError
      })?;

    insert_analytics_download_entries(db, jsr_downloads, DownloadKind::JsrMeta)
      .await?;

    let npm_downloads = analytics_client
      .query_downloads(format!(
        r#"
SELECT
  toStartOfInterval(timestamp, INTERVAL '4' HOUR) as time_bucket,
  blob2 as scope,
  blob3 as package,
  blob4 as ver,
  intDiv(sum(_sample_interval), 1) as count
FROM
  '{dataset_name}'
WHERE
  timestamp >= NOW() - INTERVAL '{time_window}' HOUR
  AND blob1 = 'npm'
GROUP BY
  time_bucket,
  scope,
  package,
  ver
ORDER BY
  time_bucket DESC
      "#
      ))
      .await
      .map_err(|e| {
        error!("Failed to query NPM downloads from Analytics Engine: {}", e);
        SharedError::InternalServerError
      })?;

    insert_analytics_download_entries(db, npm_downloads, DownloadKind::NpmTgz)
      .await?;
  };

  Ok(())
}

#[instrument(name = "tasks::clean_oauth_states", skip_all, err)]
pub async fn clean_oauth_states(db: &Database) -> TaskResult<()> {
  let cutoff = Utc::now() - Duration::hours(1);
  let deleted = db.delete_expired_oauth_states(cutoff).await?;
  tracing::info!(deleted, "cleaned up expired oauth states");
  Ok(())
}

/// Strips name and email from the `user_delete` audit tombstones of accounts
/// deleted more than a year ago. The identity data is kept for that window so
/// abuse and supply-chain attacks can still be investigated after an account
/// is deleted; afterwards only the pseudonymous identifiers remain (see
/// `Database::delete_user`). Run periodically by a cron trigger.
#[instrument(name = "tasks::anonymize_deleted_users", skip_all, err)]
pub async fn anonymize_deleted_users(db: &Database) -> TaskResult<()> {
  let cutoff = Utc::now() - Duration::days(365);
  let anonymized = db.anonymize_deleted_users(cutoff).await?;
  tracing::info!(anonymized, "anonymized deleted user tombstones");
  Ok(())
}

#[instrument(name = "tasks::clean_download_counts_4h", skip_all, err)]
pub async fn clean_download_counts_4h(db: &Database) -> TaskResult<()> {
  let cutoff = Utc::now() - Duration::days(7);
  let deleted = db.cleanup_download_counts_4h(cutoff).await?;
  tracing::info!(deleted, "cleaned up old 4h download counts");
  Ok(())
}

async fn insert_analytics_download_entries(
  db: &Database,
  records: Vec<cloudflare::DownloadRecord>,
  kind: DownloadKind,
) -> Result<(), TaskError> {
  let mut entries = Vec::with_capacity(records.len());
  for record in records {
    if let Some(entry) =
      deserialize_version_download_count_from_analytics(record, kind)
    {
      entries.push(entry);
    }
  }

  db.insert_download_entries(entries).await?;

  Ok(())
}

fn deserialize_version_download_count_from_analytics(
  record: cloudflare::DownloadRecord,
  kind: DownloadKind,
) -> Option<VersionDownloadCount> {
  // Cloudflare Analytics Engine (ClickHouse) returns datetimes as
  // "YYYY-MM-DD HH:MM:SS", not RFC3339.
  let time_bucket = chrono::NaiveDateTime::parse_from_str(
    &record.time_bucket,
    "%Y-%m-%d %H:%M:%S",
  )
  .ok()
  .unwrap()
  .and_utc();
  let scope = ScopeName::new(record.scope).ok()?;
  let package = PackageName::new(record.package).ok()?;
  let version = Version::new(&record.ver).ok()?;
  Some(VersionDownloadCount {
    time_bucket,
    scope,
    package,
    version,
    kind,
    count: i64::from_str(&record.count).unwrap(),
  })
}

/// Deliveries queued longer ago than this that never reached a terminal state
/// are assumed to have lost their hand-off to the queue and are re-driven.
/// Comfortably longer than a normal delivery, so a task still in flight is not
/// duplicated.
const STALE_EMAIL_DELIVERY_SECS: i64 = 300;

/// How many stale deliveries one sweep re-drives. Bounds the work a single
/// scheduler tick can do if a long outage of the sender has backed the queue up.
const STALE_EMAIL_SWEEP_LIMIT: i64 = 500;

/// Delivers one queued email. Driven by the email queue, which retries a
/// delivery that failed.
#[instrument(name = "tasks::send_email", skip(db, email_sender), err)]
pub async fn send_email(
  task: SendEmailTask,
  db: &Database,
  email_sender: Option<&EmailSender>,
) -> TaskResult<()> {
  let done =
    emails::deliver(db, email_sender, task.id)
      .await
      .map_err(|err| {
        error!("failed to process email delivery: {:?}", err);
        SharedError::InternalServerError
      })?;

  if done {
    Ok(())
  } else {
    // The attempt failed but is worth another; an error is how the queue is
    // told to back off and retry.
    Err(SharedError::InternalServerError.into())
  }
}

/// Re-drives emails that were queued but never delivered.
///
/// The delivery row is committed before the queue is told about it, so a
/// failure to reach the queue — or a task dropped after its retries were
/// exhausted at the queue level — leaves a row nothing will ever pick up. This
/// task, run periodically, finds those and queues them
/// again. Re-driving a delivery is safe: `deliver` no-ops on a row that has
/// already been sent.
#[instrument(name = "tasks::sweep_pending_emails", skip_all, err)]
pub async fn sweep_pending_emails(
  db: &Database,
  email_sender: Option<&EmailSender>,
  queue: Option<&Queue>,
) -> TaskResult<()> {
  let stale = db
    .list_stale_email_deliveries(
      STALE_EMAIL_DELIVERY_SECS,
      STALE_EMAIL_SWEEP_LIMIT,
    )
    .await?;

  if stale.is_empty() {
    return Ok(());
  }

  tracing::info!("re-driving {} stale email deliveries", stale.len());

  for id in stale {
    // Handing the delivery back to the queue is preferred: it retries with
    // backoff and keeps this handler quick. But if the queue cannot be reached
    // at all — it does not exist yet, or this service may not enqueue to it —
    // then every delivery is stuck behind the same failure, and a sweeper that
    // only ever enqueues would never notice. So the fallback is to deliver here
    // instead, which needs nothing but the sender.
    let queued = match queue {
      Some(queue) => {
        let body = serde_json::to_vec(&SendEmailTask { id }).unwrap();
        match queue.send(body.into()).await {
          Ok(()) => true,
          Err(err) => {
            error!(
              delivery_id = %id,
              "could not queue email delivery, sending it directly instead: {:?}",
              err
            );
            false
          }
        }
      }
      None => false,
    };

    if !queued && let Err(err) = emails::deliver(db, email_sender, id).await {
      error!(delivery_id = %id, "failed to re-drive email delivery: {:?}", err);
    }
  }

  Ok(())
}

#[cfg(test)]
mod tests {
  use deno_graph::BuildOptions;
  use deno_graph::GraphKind;
  use deno_graph::ModuleGraph;
  use deno_graph::source::MemoryLoader;
  use deno_graph::source::Source;
  use url::Url;

  use super::*;
  use crate::analysis::ModuleAnalyzer;
  use crate::test::process_tarball_setup;
  use shared::models::PublishingTaskStatus;
  use shared::npm::FIRST_NPM_LAYOUT_TARBALL_REVISION;
  use shared::test::TestSetup;
  use shared::test::create_mock_tarball;

  async fn graph_error(source: &str) -> anyhow::Error {
    let root = Url::parse("file:///mod.ts").unwrap();
    let loader = MemoryLoader::new(
      vec![(
        root.to_string(),
        Source::Module {
          specifier: root.to_string(),
          maybe_headers: None,
          content: source.to_string(),
        },
      )],
      vec![],
    );
    let module_analyzer = ModuleAnalyzer::default();
    let mut graph = ModuleGraph::new(GraphKind::All);
    graph
      .build(
        vec![root],
        vec![],
        &loader,
        BuildOptions {
          module_analyzer: &module_analyzer,
          ..Default::default()
        },
      )
      .await;
    anyhow::Error::from(graph.valid().unwrap_err())
  }

  #[tokio::test]
  async fn parse_errors_are_unbuildable() {
    let err = graph_error("export function f(a?: string = '') {}").await;
    assert!(is_unbuildable(&err), "{err:?}");

    let err = graph_error("import './missing.ts';").await;
    assert!(!is_unbuildable(&err), "{err:?}");

    assert!(!is_unbuildable(&anyhow::anyhow!("boom")));
  }

  #[tokio::test]
  async fn npm_tarball_build_keeps_published_tarballs() {
    let t = TestSetup::new().await;
    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success);

    let db = t.db();
    let scope = ScopeName::try_from("scope").unwrap();
    let name = PackageName::try_from("foo").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let tarball_path =
      s3_paths::npm_tarball_path(&scope, &name, &version, NPM_TARBALL_REVISION);
    let tarball = t
      .buckets
      .npm_bucket
      .download(tarball_path.clone().into())
      .await
      .unwrap()
      .unwrap();

    let legacy_revision = FIRST_NPM_LAYOUT_TARBALL_REVISION - 1;
    db.create_npm_tarball(NewNpmTarball {
      scope: &scope,
      name: &name,
      version: &version,
      revision: legacy_revision as i32,
      sha1: "legacy-sha1",
      sha512: "legacy-sha512",
      size: 1,
      bin: &NpmBinEntries::default(),
    })
    .await
    .unwrap();

    npm_tarball_build(
      NpmTarballBuildJob {
        scope: scope.clone(),
        name: name.clone(),
        version: version.clone(),
      },
      &db,
      t.buckets(),
      t.registry_url(),
      t.npm_url(),
      CachePurge(None),
    )
    .await
    .unwrap();

    let tarballs = db
      .list_npm_tarballs_for_version(&scope, &name, &version)
      .await
      .unwrap();
    assert_eq!(tarballs.len(), 2);
    let after = t
      .buckets
      .npm_bucket
      .download(tarball_path.into())
      .await
      .unwrap()
      .unwrap();
    assert_eq!(after, tarball);

    let manifest = t
      .buckets
      .npm_bucket
      .download(s3_paths::npm_version_manifest_path(&scope, &name).into())
      .await
      .unwrap()
      .unwrap();
    let manifest: serde_json::Value =
      serde_json::from_slice(&manifest).unwrap();
    let dist = &manifest["versions"]["1.2.3"]["dist"];
    assert_eq!(
      dist["tarball"],
      s3_paths::npm_tarball_url(
        &t.npm_url(),
        &scope,
        &name,
        &version,
        legacy_revision
      )
    );
    assert_eq!(dist["integrity"], "sha512-legacy-sha512");
  }

  async fn publish_foo(t: &TestSetup) -> (ScopeName, PackageName, Version) {
    let task = process_tarball_setup(t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success);
    (
      ScopeName::try_from("scope").unwrap(),
      PackageName::try_from("foo").unwrap(),
      Version::try_from("1.2.3").unwrap(),
    )
  }

  async fn reconcile(t: &TestSetup) {
    let pages = npm_tarball_reconcile_enqueue(
      NpmTarballReconcilePage {
        after: None,
        through: None,
      },
      &t.db(),
      &t.buckets(),
      &t.npm_url(),
      &CachePurge(None),
      None,
    )
    .await
    .unwrap();
    assert_eq!(pages, 1);
  }

  async fn advertised_dist(
    t: &TestSetup,
    scope: &ScopeName,
    name: &PackageName,
  ) -> serde_json::Value {
    let manifest = t
      .buckets
      .npm_bucket
      .download(s3_paths::npm_version_manifest_path(scope, name).into())
      .await
      .unwrap()
      .unwrap();
    let manifest: serde_json::Value =
      serde_json::from_slice(&manifest).unwrap();
    manifest["versions"]["1.2.3"]["dist"].clone()
  }

  #[tokio::test]
  async fn npm_tarball_reconcile_copies_legacy_tarballs() {
    let t = TestSetup::new().await;
    let (scope, name, version) = publish_foo(&t).await;
    let legacy_revision = FIRST_NPM_LAYOUT_TARBALL_REVISION - 1;
    let npm_path: Arc<str> =
      s3_paths::npm_tarball_path(&scope, &name, &version, NPM_TARBALL_REVISION)
        .into();
    let legacy_path: Arc<str> =
      s3_paths::npm_tarball_path(&scope, &name, &version, legacy_revision)
        .into();

    let bytes = t
      .buckets
      .npm_bucket
      .download(npm_path.clone())
      .await
      .unwrap()
      .unwrap();
    t.buckets
      .npm_bucket
      .upload(
        legacy_path,
        UploadTaskBody::Bytes(bytes.clone()),
        S3UploadOptions {
          content_type: None,
          cache_control: None,
          gzip_encoded: false,
        },
      )
      .await
      .unwrap();
    t.buckets
      .npm_bucket
      .delete_file(npm_path.clone())
      .await
      .unwrap();
    t.db()
      .set_npm_tarball_revision_for_test(
        &scope,
        &name,
        &version,
        legacy_revision as i32,
      )
      .await
      .unwrap();

    reconcile(&t).await;

    let copied = t
      .buckets
      .npm_bucket
      .download(npm_path)
      .await
      .unwrap()
      .unwrap();
    assert_eq!(copied, bytes);
    let dist = advertised_dist(&t, &scope, &name).await;
    assert_eq!(
      dist["tarball"],
      s3_paths::npm_tarball_url(
        &t.npm_url(),
        &scope,
        &name,
        &version,
        legacy_revision
      )
    );
    assert_eq!(
      dist["integrity"],
      format!("sha512-{}", sha512_base64(&bytes))
    );
  }

  #[tokio::test]
  async fn npm_tarball_reconcile_logs_missing_legacy_tarballs() {
    let t = TestSetup::new().await;
    let (scope, name, version) = publish_foo(&t).await;
    let legacy_revision = FIRST_NPM_LAYOUT_TARBALL_REVISION - 1;
    let npm_path: Arc<str> =
      s3_paths::npm_tarball_path(&scope, &name, &version, NPM_TARBALL_REVISION)
        .into();
    let legacy_path =
      s3_paths::npm_tarball_path(&scope, &name, &version, legacy_revision);
    for path in [npm_path.clone(), legacy_path.into()] {
      t.buckets.npm_bucket.delete_file(path).await.unwrap();
    }
    t.db()
      .set_npm_tarball_revision_for_test(
        &scope,
        &name,
        &version,
        legacy_revision as i32,
      )
      .await
      .unwrap();
    t.buckets
      .npm_bucket
      .delete_file(s3_paths::npm_version_manifest_path(&scope, &name).into())
      .await
      .unwrap();

    reconcile(&t).await;

    assert!(
      t.buckets
        .npm_bucket
        .download(npm_path)
        .await
        .unwrap()
        .is_none()
    );
    let dist = advertised_dist(&t, &scope, &name).await;
    assert_eq!(
      dist["tarball"],
      s3_paths::npm_tarball_url(
        &t.npm_url(),
        &scope,
        &name,
        &version,
        legacy_revision
      )
    );
  }

  async fn stale_row(
    t: &TestSetup,
    scope: &ScopeName,
    name: &PackageName,
    version: &Version,
    revision: i32,
  ) {
    t.db()
      .upsert_npm_tarball(NewNpmTarball {
        scope,
        name,
        version,
        revision,
        sha1: "stale",
        sha512: "stale",
        size: 1,
        bin: &NpmBinEntries::default(),
      })
      .await
      .unwrap();
  }

  async fn npm_layout_bytes(
    t: &TestSetup,
    scope: &ScopeName,
    name: &PackageName,
    version: &Version,
  ) -> Bytes {
    t.buckets
      .npm_bucket
      .download(
        s3_paths::npm_tarball_path(scope, name, version, NPM_TARBALL_REVISION)
          .into(),
      )
      .await
      .unwrap()
      .unwrap()
  }

  #[tokio::test]
  async fn npm_tarball_reconcile_records_served_bytes() {
    let t = TestSetup::new().await;
    let (scope, name, version) = publish_foo(&t).await;
    stale_row(&t, &scope, &name, &version, NPM_TARBALL_REVISION as i32).await;

    reconcile(&t).await;

    let bytes = npm_layout_bytes(&t, &scope, &name, &version).await;
    let tarballs = t
      .db()
      .list_npm_tarballs_for_version(&scope, &name, &version)
      .await
      .unwrap();
    assert_eq!(tarballs.len(), 1);
    assert_eq!(tarballs[0].revision, NPM_TARBALL_REVISION as i32);
    assert_eq!(tarballs[0].sha512, sha512_base64(&bytes));
    assert_eq!(tarballs[0].size, bytes.len() as i32);
    let dist = advertised_dist(&t, &scope, &name).await;
    assert_eq!(dist["integrity"], format!("sha512-{}", tarballs[0].sha512));
  }

  #[tokio::test]
  async fn npm_tarball_reconcile_records_newer_revision() {
    let t = TestSetup::new().await;
    let (scope, name, version) = publish_foo(&t).await;
    let older = FIRST_NPM_LAYOUT_TARBALL_REVISION as i32;
    t.db()
      .set_npm_tarball_revision_for_test(&scope, &name, &version, older)
      .await
      .unwrap();
    stale_row(&t, &scope, &name, &version, older).await;

    reconcile(&t).await;

    let bytes = npm_layout_bytes(&t, &scope, &name, &version).await;
    let mut tarballs = t
      .db()
      .list_npm_tarballs_for_version(&scope, &name, &version)
      .await
      .unwrap();
    tarballs.sort_by_key(|t| t.revision);
    let revisions = tarballs.iter().map(|t| t.revision).collect::<Vec<_>>();
    assert_eq!(revisions, vec![older, NPM_TARBALL_REVISION as i32]);
    assert_eq!(tarballs[0].sha512, "stale");
    let recorded = &tarballs[1];
    assert_eq!(recorded.sha512, sha512_base64(&bytes));
    let dist = advertised_dist(&t, &scope, &name).await;
    assert_eq!(dist["integrity"], format!("sha512-{}", recorded.sha512));
  }

  #[test]
  fn npm_tarball_queue_messages() {
    let build: NpmTarballQueueMessage = serde_json::from_str(
      r#"{"scope":"scope","name":"foo","version":"1.2.3"}"#,
    )
    .unwrap();
    assert!(matches!(build, NpmTarballQueueMessage::Build(_)));

    let message = NpmTarballQueueMessage::Reconcile {
      reconcile: NpmTarballReconcilePage {
        after: Some((
          ScopeName::try_from("scope").unwrap(),
          PackageName::try_from("foo").unwrap(),
        )),
        through: None,
      },
    };
    let json = serde_json::to_string(&message).unwrap();
    assert_eq!(
      json,
      r#"{"reconcile":{"after":["scope","foo"],"through":null}}"#
    );
    let parsed: NpmTarballQueueMessage = serde_json::from_str(&json).unwrap();
    assert!(matches!(parsed, NpmTarballQueueMessage::Reconcile { .. }));
  }
}
