// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use crate::router::RequestExt;
use crate::util::Fetch;
use anyhow::Context;
use axum::Router;
use axum::body::Body;
use axum::body::HttpBody;
use axum::routing::delete;
use axum::routing::get;
use axum::routing::patch;
use axum::routing::post;
use chrono::Utc;
use deno_ast::MediaType;
use deno_ast::ModuleSpecifier;
use deno_error::JsErrorBox;
use deno_graph::BuildOptions;
use deno_graph::GraphKind;
use deno_graph::Module;
use deno_graph::Resolution;
use deno_graph::WorkspaceMember;
use deno_graph::analysis::ModuleInfo;
use deno_graph::ast::ParserModuleAnalyzer;
use deno_graph::source::JsrUrlProvider;
use deno_graph::source::LoadError;
use deno_graph::source::LoadOptions;
use deno_graph::source::NullFileSystem;
use deno_semver::StackString;
use deno_semver::VersionReq;
use futures::StreamExt;
use futures::TryFutureExt;
use futures::future::Either;
use hyper::Request;
use hyper::Response;
use hyper::StatusCode;
use indexmap::IndexMap;
use indexmap::IndexSet;
use regex::Regex;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use tracing::Instrument;
use tracing::Span;
use tracing::error;
use tracing::field;
use tracing::instrument;
use url::Url;
use uuid::Uuid;

use crate::FallbackRegistryUrl;
use crate::NpmUrl;
use crate::RegistryUrl;
use crate::api::ApiMetrics;
use crate::api::ApiStats;
use crate::api::ApiStatsPackage;
use crate::api::ApiStatsPackageVersion;
use crate::auth;
use crate::iam::IamInfo;
use crate::iam::ReqIamExt;
use crate::provenance;
use crate::task_dispatch::TaskDispatch;
use crate::util;
use crate::util::RequestIdExt;
use crate::util::VersionOrLatest;
use crate::util::decode_json;
use crate::util::pagination;
use crate::util::search;
use crate::util::{ApiResult, docs_queries};
use crate::util::{CacheDuration, DocsQueries};
use shared::graph::JsrResolver;
use shared::graph::ModuleParser;

use super::ApiCreatePackageRequest;
use super::ApiDependency;
use super::ApiDependencyGraphItem;
use super::ApiDependent;
use super::ApiDownloadDataPoint;
use super::ApiError;
use super::ApiList;
use super::ApiPackage;
use super::ApiPackageDownloads;
use super::ApiPackageDownloadsRecentVersion;
use super::ApiPackageScore;
use super::ApiPackageVersion;
use super::ApiPackageVersionDocs;
use super::ApiPackageVersionSource;
use super::ApiPackageVersionWithUser;
use super::ApiProvenanceStatementRequest;
use super::ApiPublishingTask;
use super::ApiSource;
use super::ApiSourceDirEntry;
use super::ApiSourceDirEntryKind;
use super::ApiSourceLink;
use super::ApiUpdatePackageGithubRepositoryRequest;
use shared::db::CreatePackageResult;
use shared::db::CreatePublishingTaskResult;
use shared::db::Database;
use shared::docs::DocsRequest;
use shared::docs::GeneratedDocsOutput;
use shared::errors::SharedError;
use shared::external::algolia::AlgoliaClient;
use shared::external::cloudflare::CachePurge;
use shared::ids::PackageName;
use shared::ids::PackagePath;
use shared::ids::ScopeName;
use shared::ids::Version;
use shared::metadata::PackageMetadata;
use shared::metadata::VersionMetadata;
use shared::models::NewGithubRepository;
use shared::models::NewPublishingTask;
use shared::models::Package;
use shared::models::PublishingTaskError;
use shared::models::PublishingTaskStatus;
use shared::models::RuntimeCompat;
use shared::models::User;
use shared::npm::generate_npm_version_manifest;
use shared::s3::Buckets;
use shared::s3::CACHE_CONTROL_MANIFEST;
use shared::s3::S3UploadOptions;
use shared::s3::UploadTaskBody;
use shared::s3_paths::bucket_tarball_path;
use shared::{MAX_PUBLISH_TARBALL_SIZE, PublishQueue};

use super::ApiUpdatePackageRequest;
use super::ApiUpdatePackageVersionRequest;

/// The maximum number of downloads a version may have to still be deletable by
/// a scope admin.
const MAX_DELETABLE_VERSION_DOWNLOADS: i64 = 10;

pub fn package_router() -> Router {
  Router::new()
    .route(
      // Cache-busted on publish/create/delete via `package_api_cache_urls` /
      // `scope_api_cache_urls`.
      "/",
      get(util::cache(
        CacheDuration::ONE_DAY,
        util::json(list_handler),
      )),
    )
    .route("/", post(util::json(create_handler)))
    .route(
      // Cached aggressively; cache-busted on publish/yank/update/delete via
      // `package_api_cache_urls` (this endpoint has no query params, so the
      // canonical URL purge is exact).
      "/{package}",
      get(util::cache(
        CacheDuration::THIRTY_DAYS,
        util::json(get_handler),
      )),
    )
    .route("/{package}", patch(util::auth(util::json(update_handler))))
    .route("/{package}", delete(util::auth(delete_handler)))
    .route(
      // Cache-busted on publish/yank/delete. The canonical (unpaginated) URL is
      // purged exactly; paginated variants fall back to a 1-day bound.
      "/{package}/versions",
      get(util::cache(
        CacheDuration::ONE_DAY,
        util::json(list_versions_handler),
      )),
    )
    .route(
      "/{package}/dependents",
      get(util::cache(
        CacheDuration::FIVE_MINUTES,
        util::json(list_dependents_handler),
      )),
    )
    .route(
      // Refreshed by the daily download-count scrape, not by publish; a 1-day
      // TTL matches that cadence.
      "/{package}/downloads",
      get(util::cache(
        CacheDuration::ONE_DAY,
        util::json(get_downloads_handler),
      )),
    )
    .route(
      "/{package}/versions/{version}",
      get(util::cache_versioned(
        CacheDuration::ONE_MINUTE,
        CacheDuration::THIRTY_DAYS,
        util::json(get_version_handler),
      )),
    )
    .route(
      "/{package}/versions/{version}",
      post(util::auth(util::json(version_publish_handler))),
    )
    .route(
      "/{package}/versions/{version}",
      patch(util::auth(version_update_handler)),
    )
    .route(
      "/{package}/versions/{version}",
      delete(util::auth(version_delete_handler)),
    )
    .route(
      "/{package}/versions/{version}/provenance",
      post(util::auth(version_provenance_statements_handler)),
    )
    .route(
      "/{package}/versions/{version}/tarball",
      get(util::cache(CacheDuration::FOREVER, version_tarball_handler)),
    )
    .route(
      // For a specific (non-"latest") version the content is immutable, so the
      // versioned arm is cached for 30 days. The "latest" arm moves on publish
      // and can carry query params (symbol/entrypoint), so it stays short — but
      // this is the default package-page render, by far the hottest docs call,
      // so 5 minutes (vs 60s) cuts its origin rate ~5x while staying fresh
      // enough that a new publish appears promptly.
      "/{package}/versions/{version}/docs",
      get(
        // `_shared`: the docs response is identity-independent (private
        // packages opt out), so the lb may serve it from its shared cache to
        // authenticated callers too, rather than bypassing cache on auth.
        util::cache_versioned_shared(
          CacheDuration::FIVE_MINUTES,
          CacheDuration::THIRTY_DAYS,
          util::json(get_docs_handler),
        ),
      ),
    )
    .route(
      // `_shared`: like `docs` above, both search payloads are derived purely
      // from the published version (private packages opt out), so
      // the lb may serve them from its shared cache to authenticated callers
      // instead of bypassing on auth.
      "/{package}/versions/{version}/docs/search",
      get(util::cache_versioned_shared(
        CacheDuration::FIVE_MINUTES,
        CacheDuration::THIRTY_DAYS,
        util::json(get_docs_search_handler),
      )),
    )
    .route(
      "/{package}/versions/{version}/docs/search_structured",
      get(util::cache_versioned_shared(
        CacheDuration::FIVE_MINUTES,
        CacheDuration::THIRTY_DAYS,
        util::json(get_docs_search_structured_handler),
      )),
    )
    .route(
      "/{package}/versions/{version}/source",
      get(util::cache_versioned(
        CacheDuration::FIVE_MINUTES,
        CacheDuration::THIRTY_DAYS,
        util::json(get_source_handler),
      )),
    )
    .route(
      // Both versions are immutable, so the diff between them never changes.
      // `_shared`: identity-independent (see docs above), so the lb shares it
      // across authenticated callers.
      "/{package}/diff/{old_version}/{new_version}",
      get(util::cache_shared(
        CacheDuration::THIRTY_DAYS,
        util::json(get_diff_handler),
      )),
    )
    .route(
      "/{package}/versions/{version}/dependencies",
      get(util::cache_versioned(
        CacheDuration::ONE_MINUTE,
        CacheDuration::THIRTY_DAYS,
        util::json(list_dependencies_handler),
      )),
    )
    .route(
      // The graph is resolved live — a `jsr:` range in the package's source
      // picks up whatever version matches it today — so even a pinned version
      // is not immutable, and a day is the ceiling rather than the obvious
      // answer. "latest" moves on publish on top of that, so it stays short;
      // it used to be pinned for a day along with everything else.
      //
      // `_shared`: for public packages the handler reads nothing but the
      // buckets, keyed by scope, package and version, so the
      // response is identity-independent and the lb may serve it from its
      // shared cache to authenticated callers. Without this every signed-in
      // view of a dependency graph bypassed the cache and paid the full cold
      // build, which is by far the most expensive handler in the API.
      "/{package}/versions/{version}/dependencies/graph",
      get(util::cache_versioned_shared(
        CacheDuration::FIVE_MINUTES,
        CacheDuration::ONE_DAY,
        util::json(get_dependencies_graph_handler),
      )),
    )
    .route(
      "/{package}/publishing_tasks",
      get(util::json(list_publishing_tasks_handler)),
    )
    .route(
      "/{package}/score",
      get(util::cache(
        CacheDuration::FIVE_MINUTES,
        util::json(get_score_handler),
      )),
    )
    .route(
      "/{package}/check-access",
      get(util::auth(check_access_handler)),
    )
}

#[instrument(name = "GET /api/packages", skip(req), fields(query))]
pub async fn global_list_handler(
  req: Request<Body>,
) -> ApiResult<ApiList<ApiPackage>> {
  let db = req.data::<Database>().unwrap();

  let (start, limit) = pagination(&req);
  // Strip '@' prefix so scopes can still be searched.
  let maybe_search =
    search(&req).map(|query| query.strip_prefix('@').unwrap_or(query));
  if let Some(search) = maybe_search {
    Span::current().record("query", search);
  }

  let github_repo_id = req
    .query("gitHubRepoId")
    .map(|github_repo_id| {
      github_repo_id
        .parse::<i64>()
        .context("Failed to parse 'gitHubRepoId' query")
    })
    .transpose()?;

  let (total, packages) = db
    .list_packages(start, limit, maybe_search, github_repo_id, None)
    .await?;
  Ok(ApiList {
    items: packages.into_iter().map(ApiPackage::from).collect(),
    total,
  })
}

#[instrument(name = "GET /api/stats", skip(req))]
pub async fn global_stats_handler(req: Request<Body>) -> ApiResult<ApiStats> {
  let db = req.data::<Database>().unwrap();

  let (newest, updated, featured) = db.package_stats().await?;

  Ok(ApiStats {
    newest: newest.into_iter().map(ApiStatsPackage::from).collect(),
    updated: updated
      .into_iter()
      .map(ApiStatsPackageVersion::from)
      .collect(),
    featured: featured.into_iter().map(ApiStatsPackage::from).collect(),
  })
}

#[instrument(name = "GET /api/metrics", skip(req))]
pub async fn global_metrics_handler(
  req: Request<Body>,
) -> ApiResult<ApiMetrics> {
  let db = req.data::<Database>().unwrap();
  let metrics = db.metrics().await?;
  Ok(metrics)
}

#[instrument(
  name = "GET /api/scopes/:scope/packages",
  skip(req),
  fields(scope)
)]
pub async fn list_handler(
  req: Request<Body>,
) -> ApiResult<ApiList<ApiPackage>> {
  let scope = req.param_scope()?;
  Span::current().record("scope", field::display(&scope));

  let (start, limit) = pagination(&req);

  let db = req.data::<Database>().unwrap();
  db.get_scope(&scope).await?.ok_or(ApiError::ScopeNotFound)?;

  let iam = req.iam();
  let can_see_archived = iam.check_scope_admin_access(&scope).await.is_ok();
  let can_see_private = iam.is_scope_member(&scope).await;
  let (total, packages) = db
    .list_packages_by_scope(
      &scope,
      can_see_archived,
      can_see_private,
      start,
      limit,
    )
    .await?;

  Ok(ApiList {
    items: packages.into_iter().map(ApiPackage::from).collect(),
    total,
  })
}

#[instrument(
  name = "POST /api/scopes/:scope/packages",
  skip(req),
  fields(scope, package)
)]
pub async fn create_handler(mut req: Request<Body>) -> ApiResult<ApiPackage> {
  let scope = req.param_scope()?;
  Span::current().record("scope", field::display(&scope));

  let ApiCreatePackageRequest {
    package: package_name,
  } = decode_json(&mut req).await?;
  Span::current().record("package", field::display(&package_name));

  let iam = req.iam();
  iam.check_scope_write_access(&scope).await?;

  let db = req.data::<Database>().unwrap();

  if db.check_is_bad_word(&package_name.to_string()).await? {
    return Err(ApiError::PackageNameNotAllowed);
  }

  let res = db.create_package(&scope, &package_name).await?;
  let package = match res {
    CreatePackageResult::Ok(package) => package,
    CreatePackageResult::AlreadyExists => {
      return Err(ApiError::PackageAlreadyExists);
    }
    CreatePackageResult::PackageLimitExceeded(limit) => {
      return Err(ApiError::PackageLimitExceeded { limit });
    }
    CreatePackageResult::WeeklyPackageLimitExceeded(limit) => {
      return Err(ApiError::WeeklyPackageLimitExceeded { limit });
    }
  };

  let algolia_client = req.data::<Option<AlgoliaClient>>().unwrap();
  if let Some(algolia_client) = algolia_client {
    algolia_client.upsert_package(&package, &Default::default());
  }

  // The new package changes the scope's package list and scope info.
  let registry_url = &req.data::<RegistryUrl>().unwrap().0;
  let cache_purge = req.data::<CachePurge>().unwrap();
  cache_purge
    .purge(shared::s3_paths::scope_api_cache_urls(registry_url, &scope))
    .await;

  Ok(ApiPackage::from((package, None, Default::default())))
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package",
  skip(req),
  fields(scope, package)
)]
pub async fn get_handler(req: Request<Body>) -> ApiResult<ApiPackage> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;

  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let db = req.data::<Database>().unwrap();
  let res_package = db
    .get_package(&scope, &package)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package, res_package.0.is_private)
    .await?;

  let mut api_package = ApiPackage::from(res_package);

  if let Some(latest_v) = &api_package.latest_version {
    let latest_version = Version::new(latest_v).unwrap();
    let dependency_count = db
      .count_package_dependencies(&scope, &package, &latest_version)
      .await?;
    api_package.dependency_count = dependency_count as u64;
  }

  let dependent_count_cache =
    req.data::<shared::db::DependentCountCache>().unwrap();
  let dependent_count = dependent_count_cache
    .count_package_dependents(db, &scope, &package)
    .await?;
  api_package.dependent_count = dependent_count as u64;

  Ok(api_package)
}

#[instrument(
  name = "PATCH /api/scopes/:scope/packages/:package",
  skip(req),
  fields(scope, package)
)]
pub async fn update_handler(mut req: Request<Body>) -> ApiResult<ApiPackage> {
  let scope = req.param_scope()?;
  let package_name = req.param_package()?;

  let body: ApiUpdatePackageRequest = decode_json(&mut req).await?;

  let db: &Database = req.data::<Database>().unwrap();
  let algolia_client = req.data::<Option<AlgoliaClient>>().unwrap();

  let (package, repo, meta) = db
    .get_package(&scope, &package_name)
    .await?
    .ok_or(ApiError::PackageNotFound)?;
  let is_private = package.is_private;

  let iam = req.iam();
  // Updating if a package is featured is allowed for admins, update package
  // description is allowed for all members, updating the repo
  // requires admin permissions because it extends who can publish new
  // versions (anyone with write access to the repo).
  let (user, sudo) = if matches!(body, ApiUpdatePackageRequest::IsFeatured(_)) {
    let user = iam.check_admin_access()?;
    (user, true)
  } else if matches!(body, ApiUpdatePackageRequest::Description(_)) {
    iam.check_scope_write_access(&scope).await?
  } else {
    iam.check_scope_admin_access(&scope).await?
  };

  if package.is_archived
    && !matches!(body, ApiUpdatePackageRequest::IsArchived(_))
  {
    return Err(ApiError::PackageArchived);
  }

  // Every update variant mutates the aggressively-cached `:package` response,
  // so cache-bust it (and the scope aggregates) afterwards.
  let registry_url = req.data::<RegistryUrl>().unwrap().0.clone();
  let purge_urls = shared::s3_paths::package_api_cache_urls(
    &registry_url,
    &scope,
    &package_name,
  );

  let result: Result<ApiPackage, ApiError> = match body {
    ApiUpdatePackageRequest::Description(description) => {
      let npm_url = &req.data::<NpmUrl>().unwrap().0;
      let buckets = req.data::<Buckets>().unwrap().clone();
      let cache_purge = req.data::<CachePurge>().unwrap();
      let package = update_description(
        db,
        npm_url,
        &buckets,
        cache_purge,
        algolia_client,
        &user.id,
        sudo,
        &scope,
        &package_name,
        description,
      )
      .await?;
      Ok(ApiPackage::from((package, repo, meta)))
    }
    ApiUpdatePackageRequest::GithubRepository(None) => {
      let npm_url = &req.data::<NpmUrl>().unwrap().0;
      let buckets = req.data::<Buckets>().unwrap();
      let cache_purge = req.data::<CachePurge>().unwrap();
      let package = db
        .delete_package_github_repository(&user.id, sudo, &scope, &package_name)
        .await?;
      // The GitHub repository is embedded in the package `meta.json` and the
      // npm compatibility manifest, so regenerate them.
      upload_package_manifests(
        db,
        buckets,
        &registry_url,
        npm_url,
        cache_purge,
        &scope,
        &package_name,
        is_private,
      )
      .await?;
      Ok(ApiPackage::from((package, None, meta)))
    }
    ApiUpdatePackageRequest::GithubRepository(Some(repo)) => {
      let npm_url = &req.data::<NpmUrl>().unwrap().0;
      let buckets = req.data::<Buckets>().unwrap();
      let cache_purge = req.data::<CachePurge>().unwrap();
      let github_oauth2_client =
        req.data::<auth::github::Oauth2Client>().unwrap();
      let package = update_github_repository(
        &user.id,
        sudo,
        user,
        db,
        github_oauth2_client,
        &scope,
        &package_name,
        repo,
      )
      .await?;
      // The GitHub repository is embedded in the package `meta.json` and the
      // npm compatibility manifest, so regenerate them.
      upload_package_manifests(
        db,
        buckets,
        &registry_url,
        npm_url,
        cache_purge,
        &scope,
        &package_name,
        is_private,
      )
      .await?;
      Ok(package)
    }
    ApiUpdatePackageRequest::RuntimeCompat(runtime_compat) => {
      let runtime_compat: RuntimeCompat = runtime_compat.into();
      let package = db
        .update_package_runtime_compat(
          &user.id,
          sudo,
          &scope,
          &package_name,
          &runtime_compat,
        )
        .await?;
      if let Some(algolia_client) = algolia_client {
        algolia_client.upsert_package(&package, &meta);
      }
      Ok(ApiPackage::from((package, repo, meta)))
    }
    ApiUpdatePackageRequest::IsFeatured(is_featured) => {
      let package = db
        .update_package_is_featured(
          &user.id,
          &scope,
          &package_name,
          is_featured,
        )
        .await?;
      Ok(ApiPackage::from((package, repo, meta)))
    }
    ApiUpdatePackageRequest::IsArchived(is_archived) => {
      let package = db
        .update_package_is_archived(
          &user.id,
          sudo,
          &scope,
          &package_name,
          is_archived,
        )
        .await?;

      if let Some(algolia_client) = algolia_client {
        if package.is_archived {
          algolia_client.delete_package(&scope, &package.name);
        } else {
          algolia_client.upsert_package(&package, &meta);
        }
      }

      Ok(ApiPackage::from((package, repo, meta)))
    }
    ApiUpdatePackageRequest::ReadmeSource(source) => {
      let package = db
        .update_package_source(
          &user.id,
          sudo,
          &scope,
          &package_name,
          source.into(),
        )
        .await?;

      Ok(ApiPackage::from((package, repo, meta)))
    }
    ApiUpdatePackageRequest::IsPrivate(is_private) => {
      // Artifacts (module files, npm tarballs, manifests) are uploaded to
      // either the public or the private bucket at publish time and are not
      // migrated on a visibility change. Allowing a toggle on a package with
      // published versions would leave private files publicly served (or
      // public packages broken), so only empty packages may be toggled.
      if package.is_private != is_private && package.version_count > 0 {
        return Err(ApiError::PackageVisibilityChangeNotAllowed);
      }
      let package = db
        .update_package_is_private(
          &user.id,
          sudo,
          &scope,
          &package_name,
          is_private,
        )
        .await?;

      if let Some(algolia_client) = algolia_client {
        if package.is_private {
          algolia_client.delete_package(&scope, &package.name);
        } else {
          algolia_client.upsert_package(&package, &meta);
        }
      }

      Ok(ApiPackage::from((package, repo, meta)))
    }
  };

  let result = result?;
  let cache_purge = req.data::<CachePurge>().unwrap();
  cache_purge.purge(purge_urls).await;

  Ok(result)
}

#[allow(clippy::too_many_arguments)]
#[instrument(
  skip(
    db,
    npm_url,
    buckets,
    cache_purge,
    algolia_client,
    actor_id,
    is_sudo,
    scope,
    package_name
  ),
  err,
  fields(description)
)]
async fn update_description(
  db: &Database,
  npm_url: &Url,
  buckets: &Buckets,
  cache_purge: &CachePurge,
  algolia_client: &Option<AlgoliaClient>,
  actor_id: &Uuid,
  is_sudo: bool,
  scope: &ScopeName,
  package_name: &PackageName,
  description: String,
) -> Result<Package, ApiError> {
  let description = description.trim().replace('\n', " ").replace('\r', "");

  if description.len() > 250 {
    return Err(
      SharedError::MalformedRequest {
        msg: "description must not be longer than 250 characters".into(),
      }
      .into(),
    );
  }

  if description.contains(|c: char| c.is_control()) {
    return Err(
      SharedError::MalformedRequest {
        msg: "description must not contain control characters".into(),
      }
      .into(),
    );
  }

  let (package, _, meta) = db
    .update_package_description(
      actor_id,
      is_sudo,
      scope,
      package_name,
      &description,
    )
    .await?;

  if let Some(algolia_client) = algolia_client {
    algolia_client.upsert_package(&package, &meta);
  }

  let npm_version_manifest_path =
    shared::s3_paths::npm_version_manifest_path(scope, &package.name);
  let npm_version_manifest =
    generate_npm_version_manifest(db, npm_url, scope, &package.name).await?;
  let content = serde_json::to_vec_pretty(&npm_version_manifest)?;
  buckets
    .npm(package.is_private)
    .upload(
      npm_version_manifest_path.into(),
      shared::s3::UploadTaskBody::Bytes(content.into()),
      S3UploadOptions {
        content_type: Some("application/json".into()),
        cache_control: Some(CACHE_CONTROL_MANIFEST.into()),
        gzip_encoded: false,
      },
    )
    .await?;

  cache_purge
    .purge(shared::s3_paths::npm_version_manifest_purge_urls(
      npm_url,
      scope,
      &package.name,
    ))
    .await;

  Ok(package)
}

#[allow(clippy::too_many_arguments)]
#[instrument(skip(db, scope, package, github_oauth2_client, req), fields(repo.owner = req.owner, repo.name = req.name))]
async fn update_github_repository(
  actor_id: &Uuid,
  is_sudo: bool,
  user: &User,
  db: &Database,
  github_oauth2_client: &auth::github::Oauth2Client,
  scope: &ScopeName,
  package: &PackageName,
  req: ApiUpdatePackageGithubRepositoryRequest,
) -> Result<ApiPackage, ApiError> {
  let gh_user_id = user.github_id.ok_or_else(|| {
    error!("user is not linked to a GitHub account");
    SharedError::InternalServerError
  })?;

  let ghid = db.get_github_identity(gh_user_id).await?;
  let mut new_ghid = ghid.into();
  let access_token =
    auth::github::access_token(db, github_oauth2_client, &mut new_ghid).await?;
  let github_u2s_client =
    crate::external::github::GitHubUserClient::new(access_token);

  let repo = github_u2s_client
    .get_repo(&req.owner, &req.name)
    .await
    .map_err(|err| {
      if err.to_string().contains("SAML enforcement") {
        ApiError::GithubSamlEnforcement
      } else {
        err.into()
      }
    })?
    .ok_or(ApiError::GithubRepositoryNotFound)?;

  if repo.visibility != "public" {
    return Err(ApiError::GithubRepositoryNotPublic);
  }

  if !repo.permissions.push {
    return Err(ApiError::GithubRepositoryNotAuthorized);
  }

  let new_repo = NewGithubRepository {
    id: repo.id,
    owner: &repo.owner.login,
    name: &repo.name,
  };

  let (package, repo, score) = db
    .update_package_github_repository(
      actor_id, is_sudo, scope, package, new_repo,
    )
    .await?;

  Ok(ApiPackage::from((package, Some(repo), score)))
}

/// Regenerates the package-level `meta.json` and the npm compatibility
/// version manifest from the current database state, uploads them to their
/// buckets, and purges their CDN cache entries.
#[allow(clippy::too_many_arguments)]
async fn upload_package_manifests(
  db: &Database,
  buckets: &Buckets,
  registry_url: &Url,
  npm_url: &Url,
  cache_purge: &CachePurge,
  scope: &ScopeName,
  package: &PackageName,
  is_private: bool,
) -> Result<(), ApiError> {
  let package_metadata_path =
    shared::s3_paths::package_metadata(scope, package);
  let package_metadata = PackageMetadata::create(db, scope, package).await?;
  let content = serde_json::to_vec(&package_metadata)?;
  buckets
    .modules(is_private)
    .upload(
      package_metadata_path.into(),
      UploadTaskBody::Bytes(content.into()),
      S3UploadOptions {
        content_type: Some("application/json".into()),
        cache_control: Some(CACHE_CONTROL_MANIFEST.into()),
        gzip_encoded: false,
      },
    )
    .await?;

  let npm_version_manifest_path =
    shared::s3_paths::npm_version_manifest_path(scope, package);
  let npm_version_manifest =
    generate_npm_version_manifest(db, npm_url, scope, package).await?;
  let content = serde_json::to_vec_pretty(&npm_version_manifest)?;
  buckets
    .npm(is_private)
    .upload(
      npm_version_manifest_path.into(),
      UploadTaskBody::Bytes(content.into()),
      S3UploadOptions {
        content_type: Some("application/json".into()),
        cache_control: Some(CACHE_CONTROL_MANIFEST.into()),
        gzip_encoded: false,
      },
    )
    .await?;

  let mut purge_urls =
    shared::s3_paths::package_metadata_purge_urls(registry_url, scope, package);
  purge_urls.extend(shared::s3_paths::npm_version_manifest_purge_urls(
    npm_url, scope, package,
  ));
  cache_purge.purge(purge_urls).await;

  Ok(())
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions",
  skip(req),
  fields(scope, package)
)]
pub async fn list_versions_handler(
  req: Request<Body>,
) -> ApiResult<ApiList<ApiPackageVersionWithUser>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;

  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let (start, limit) = pagination(&req);

  let db = req.data::<Database>().unwrap();

  check_read_access(&req, db, &scope, &package).await?;

  let (total, versions) = db
    .list_package_versions_paginated(&scope, &package, start, limit)
    .await?;

  Ok(ApiList {
    items: versions
      .into_iter()
      .map(ApiPackageVersionWithUser::from)
      .collect(),
    total,
  })
}

#[instrument(
  name = "DELETE /api/scopes/:scope/packages/:package",
  skip(req),
  fields(scope, package)
)]
pub async fn delete_handler(req: Request<Body>) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;

  let db: &Database = req.data::<Database>().unwrap();

  let _ = db
    .get_package(&scope, &package)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  let iam = req.iam();
  let (user, sudo) = iam.check_scope_admin_access(&scope).await?;

  let deleted = db.delete_package(&user.id, sudo, &scope, &package).await?;
  if !deleted {
    return Err(ApiError::PackageNotEmpty);
  }

  let algolia_client = req.data::<Option<AlgoliaClient>>().unwrap();
  if let Some(algolia_client) = algolia_client {
    algolia_client.delete_package(&scope, &package);
  }

  let registry_url = &req.data::<RegistryUrl>().unwrap().0;
  let cache_purge = req.data::<CachePurge>().unwrap();
  cache_purge
    .purge(shared::s3_paths::package_api_cache_urls(
      registry_url,
      &scope,
      &package,
    ))
    .await;

  let res = Response::builder()
    .status(StatusCode::NO_CONTENT)
    .body(Body::empty())
    .unwrap();
  Ok(res)
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version",
  skip(req),
  fields(scope, package, version)
)]
pub async fn get_version_handler(
  req: Request<Body>,
) -> ApiResult<ApiPackageVersion> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version_or_latest()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  let db = req.data::<Database>().unwrap();
  check_read_access(&req, db, &scope, &package).await?;

  let maybe_version = match version {
    VersionOrLatest::Version(version) => {
      db.get_package_version_with_newer_versions_count(
        &scope, &package, &version,
      )
      .await?
    }
    VersionOrLatest::Latest => {
      db.get_latest_unyanked_version_for_package_with_newer_versions_count(
        &scope, &package,
      )
      .await?
    }
  };

  let version = maybe_version.ok_or(SharedError::PackageVersionNotFound)?;

  Ok(ApiPackageVersion::from(version))
}

#[instrument(
  name = "POST /api/scopes/:scope/packages/:package/versions/:version",
  skip(req),
  fields(scope, package, version)
)]
pub async fn version_publish_handler(
  req: Request<Body>,
) -> ApiResult<ApiPublishingTask> {
  let package_scope = req.param_scope()?;
  let package_name = req.param_package()?;
  let package_version = req.param_version()?;
  Span::current().record("scope", field::display(&package_scope));
  Span::current().record("package", field::display(&package_name));
  Span::current().record("version", field::display(&package_version));
  let config_file =
    PackagePath::try_from(&**req.query("config").ok_or_else(|| {
      let msg = "Missing query parameter 'config'".into();
      SharedError::MalformedRequest { msg }
    })?)
    .map_err(|err| {
      let msg = format!(
        "failed to parse query parameter 'config' with value '{}': {err}",
        req.query("config").unwrap()
      )
      .into();
      SharedError::MalformedRequest { msg }
    })?;

  // If there is a content-length header, check it isn't too big.
  // We don't rely on this, we will also check MAX_PAYLOAD_SIZE later.
  if let Some(size) = req.body().size_hint().upper()
    && size > MAX_PUBLISH_TARBALL_SIZE
  {
    return Err(ApiError::TarballSizeLimitExceeded {
      size,
      max_size: MAX_PUBLISH_TARBALL_SIZE,
    });
  }

  // Ensure the upload is gzip encoded.
  match req.headers().get(hyper::header::CONTENT_ENCODING) {
    Some(val) if val == "gzip" => (),
    _ => return Err(ApiError::MissingGzipContentEncoding),
  }

  let db = req.data::<Database>().unwrap().clone();
  let buckets = req.data::<Buckets>().unwrap().clone();
  let publish_queue = req.data::<PublishQueue>().unwrap().0.clone();
  let task_dispatch = req.data::<TaskDispatch>().unwrap().clone();

  let iam = req.iam();
  let (access_restriction, user_id) = iam
    .check_publish_access(&package_scope, &package_name, &package_version)
    .await?;

  let (package, _, _) = db
    .get_package(&package_scope, &package_name)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  if package.is_archived {
    return Err(ApiError::PackageArchived);
  }

  let res = db
    .create_publishing_task(NewPublishingTask {
      user_id,
      package_scope: &package.scope,
      package_name: &package.name,
      package_version: &package_version,
      config_file: &config_file,
    })
    .await?;
  let (publishing_task, user) = match res {
    CreatePublishingTaskResult::Created(publishing_task) => publishing_task,
    CreatePublishingTaskResult::Exists(task) => {
      return Err(ApiError::DuplicateVersionPublish {
        task: Box::new(task.into()),
      });
    }
    CreatePublishingTaskResult::WeeklyPublishAttemptsLimitExceeded(limit) => {
      return Err(ApiError::WeeklyPublishAttemptsLimitExceeded { limit });
    }
  };

  // The task row now exists as `pending`, and `create_publishing_task` turns
  // away every other publish of this version until it reaches `failure`. If
  // anything below fails, the task is never enqueued, so fail it here to let
  // the client retry instead of waiting on a task nothing will pick up.
  let publishing_task_id = publishing_task.id;
  let res = async {
    let s3_path = bucket_tarball_path(publishing_task.id);

    let size_hint = req
      .headers()
      .get(hyper::header::CONTENT_LENGTH)
      .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
      .map_or(0, |len| len.min(MAX_PUBLISH_TARBALL_SIZE) as usize);
    let body = req.into_body().into_data_stream();
    let total_size = Arc::new(AtomicU64::new(0));
    let total_size_ = total_size.clone();

    let hash = Arc::new(Mutex::new(Some(sha2::Sha256::new())));

    let hash_ = hash.clone();
    let stream = body.map(move |res| match res {
      Ok(bytes) => {
        hash_.lock().unwrap().as_mut().unwrap().update(&bytes);
        total_size_.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        if total_size_.load(Ordering::SeqCst) > MAX_PUBLISH_TARBALL_SIZE {
          Err(io::Error::other("Payload too large"))
        } else {
          Ok(bytes)
        }
      }
      Err(err) => Err(io::Error::other(err)),
    });

    let upload_result = buckets
      .publishing_bucket
      .upload(
        s3_path.into(),
        crate::s3::UploadTaskBody::Stream(Box::new(stream), size_hint),
        S3UploadOptions {
          content_type: Some("application/x-tar".into()),
          cache_control: None,
          gzip_encoded: true,
        },
      )
      .await;

    let hash = hash.lock().unwrap().take().unwrap().finalize();
    let hash = format!("sha256-{:02x}", hash);
    if let Some(tarball_hash) = access_restriction.tarball_hash
      && tarball_hash != hash
    {
      tracing::warn!(
        "Tarball hash mismatch: expected {}, got {}",
        tarball_hash,
        hash
      );
      return Err(ApiError::MissingPermission);
    }

    // If the upload failed due to the size limit, report that instead.
    let total_size = total_size.load(Ordering::SeqCst);
    if total_size > MAX_PUBLISH_TARBALL_SIZE {
      return Err(ApiError::TarballSizeLimitExceeded {
        size: total_size,
        max_size: MAX_PUBLISH_TARBALL_SIZE,
      });
    }

    // Otherwise, we can just propagate the error.
    upload_result?;

    if let Some(queue) = publish_queue {
      let body = serde_json::to_vec(&publishing_task.id).unwrap();
      queue.send(body.into()).await?;
    } else {
      // No queue (local development): ask the tasks service to publish now.
      let publishing_task_id = publishing_task.id;
      crate::util::spawn_background(
        async move {
          if let Err(err) = task_dispatch.publish(publishing_task_id).await {
            error!("publish of {publishing_task_id} failed: {err:?}");
          }
        }
        .instrument(Span::current()),
      );
    }

    Ok::<_, ApiError>(())
  }
  .await;
  if let Err(err) = res {
    fail_unqueued_publishing_task(&db, publishing_task_id, &err).await;
    return Err(err);
  }

  Ok((publishing_task, user).into())
}

/// Mark a publishing task that never reached the publish queue as failed, so
/// the version can be published again.
async fn fail_unqueued_publishing_task(
  db: &Database,
  id: Uuid,
  err: &ApiError,
) {
  let error = PublishingTaskError {
    code: err.code().to_string(),
    message: err.message().into_owned(),
  };
  // A failed update only means the task stays `pending` until the stale-task
  // reaper re-drives it, so log and move on.
  if let Err(db_err) = db
    .update_publishing_task_status(
      None,
      id,
      PublishingTaskStatus::Pending,
      PublishingTaskStatus::Failure,
      Some(error),
    )
    .await
  {
    error!("failed to mark unqueued publishing task {id} as failed: {db_err}");
  }
}

#[instrument(
  name = "POST /api/scopes/:scope/packages/:package/versions/:version/provenance",
  skip(req),
  fields(scope, package, version)
)]
pub async fn version_provenance_statements_handler(
  mut req: Request<Body>,
) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version()?;

  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  let body: ApiProvenanceStatementRequest = decode_json(&mut req).await?;

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();
  let algolia_client = req.data::<Option<AlgoliaClient>>().unwrap().clone();

  let iam = req.iam();
  iam.check_publish_access(&scope, &package, &version).await?;

  // The signing certificate's identity must match the repository linked to the
  // package, if any.
  let (db_package, github_repository, meta) =
    db.get_package(&scope, &package).await?.ok_or_else(|| {
      error!("package not found when inserting provenance statement");
      SharedError::InternalServerError
    })?;
  let expected_repo = github_repository.map(|repo| (repo.owner, repo.name));

  // The attestation's `subject.digest.sha256` is the SHA-256 of the published
  // `<version>_meta.json`, which the publishing client fetches back from the
  // registry after the version is created. Hash the stored manifest here and
  // require the attestation to match it. Fail closed if there is no manifest.
  let manifest_digest = version_manifest_digest(
    buckets,
    &scope,
    &package,
    &version,
    db_package.is_private,
  )
  .await?
  .ok_or_else(|| {
    error!("no published manifest for version when verifying provenance");
    SharedError::InternalServerError
  })?;

  let name = format!("pkg:jsr/@{}/{}@{}", scope, package, version);
  let rekor_log_id =
    provenance::verify(name, expected_repo, &manifest_digest, body.bundle)?;

  db.insert_provenance_statement(&scope, &package, &version, &rekor_log_id)
    .await?;

  if let Some(algolia_client) = algolia_client {
    algolia_client.upsert_package(&db_package, &meta);
  }

  Ok(
    Response::builder()
      .status(StatusCode::NO_CONTENT)
      .body(Body::empty())
      .unwrap(),
  )
}

/// The hex SHA-256 of the published `<version>_meta.json`, or `None` if the
/// version has no manifest stored yet.
///
/// This is the artifact SLSA provenance attests over: the publishing client
/// fetches `<version>_meta.json` back from the registry once the version is
/// live and puts its digest in the attestation's subject. The manifest carries
/// a checksum for every file in the version, so it transitively covers the
/// published contents. The bytes hashed here are the exact bytes the registry
/// serves, so the two digests are directly comparable.
async fn version_manifest_digest(
  buckets: &Buckets,
  scope: &ScopeName,
  package: &PackageName,
  version: &Version,
  is_private: bool,
) -> Result<Option<String>, ApiError> {
  let path = shared::s3_paths::version_metadata(scope, package, version);
  let Some(manifest) =
    buckets.modules(is_private).download(path.into()).await?
  else {
    return Ok(None);
  };
  Ok(Some(format!(
    "{:x}",
    sha2::Sha256::digest(manifest.as_ref())
  )))
}

#[instrument(
  name = "PATCH /api/scopes/:scope/packages/:package/versions/:version",
  skip(req),
  fields(scope, package, version)
)]
pub async fn version_update_handler(
  mut req: Request<Body>,
) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  // WARNING: if an additional option gets added, then yanked time rendering needs to be changed in package/versions.tsx
  let body: ApiUpdatePackageVersionRequest = decode_json(&mut req).await?;

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap().clone();
  let registry_url = &req.data::<RegistryUrl>().unwrap().0;
  let npm_url = &req.data::<NpmUrl>().unwrap().0;
  let cache_purge = req.data::<CachePurge>().unwrap();

  let iam = req.iam();
  let (user, sudo) = iam.check_scope_admin_access(&scope).await?;

  let is_private = db
    .get_package_is_private(&scope, &package)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  db.yank_package_version(
    &user.id,
    sudo,
    &scope,
    &package,
    &version,
    body.yanked,
  )
  .await?;

  upload_package_manifests(
    db,
    &buckets,
    registry_url,
    npm_url,
    cache_purge,
    &scope,
    &package,
    is_private,
  )
  .await?;

  cache_purge
    .purge(shared::s3_paths::package_api_cache_urls(
      registry_url,
      &scope,
      &package,
    ))
    .await;

  Ok(
    Response::builder()
      .status(StatusCode::NO_CONTENT)
      .body(Body::empty())
      .unwrap(),
  )
}

#[instrument(
  name = "DELETE /api/scopes/:scope/packages/:package/versions/:version",
  skip(req),
  fields(scope, package, version)
)]
pub async fn version_delete_handler(
  req: Request<Body>,
) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap().clone();
  let registry_url = &req.data::<RegistryUrl>().unwrap().0;
  let npm_url = &req.data::<NpmUrl>().unwrap().0;
  let cache_purge = req.data::<CachePurge>().unwrap();
  let algolia_client = req.data::<Option<AlgoliaClient>>().unwrap().clone();
  let iam_sudo = req.context::<IamInfo>().unwrap().sudo;

  let iam = req.iam();
  let (user, sudo) = iam.check_scope_admin_access(&scope).await?;
  // `check_scope_admin_access` only reports sudo for staff that are not scope
  // members, so also treat a staff scope admin with sudo enabled as sudo.
  let sudo = sudo || (user.is_staff && iam_sudo);
  let user_id = user.id;

  let package_version = db
    .get_package_version(&scope, &package, &version)
    .await?
    .ok_or(SharedError::PackageVersionNotFound)?;

  if !sudo {
    if Utc::now() - package_version.created_at > chrono::Duration::hours(24) {
      return Err(ApiError::DeleteVersionTooOld);
    }

    let downloads = db
      .get_package_version_total_downloads(&scope, &package, &version)
      .await?;
    if downloads >= MAX_DELETABLE_VERSION_DOWNLOADS {
      return Err(ApiError::DeleteVersionTooManyDownloads);
    }
  }

  let constraints = db
    .list_package_dependent_constraints(&scope, &package)
    .await?;
  if !constraints.is_empty() {
    // A dependent constraint only blocks deletion if this version is the sole
    // remaining non-yanked version satisfying it. Dependents that can resolve
    // to a sibling version are not broken by the deletion, so a broad range
    // (like a wildcard) does not pin every version of the package.
    let remaining_versions = db
      .list_package_versions_for_metadata(&scope, &package)
      .await?
      .into_iter()
      .filter(|v| !v.is_yanked && v.version != version)
      .map(|v| v.version)
      .collect::<Vec<_>>();
    for constraint in constraints {
      let blocking = match VersionReq::parse_from_specifier(&constraint) {
        Ok(req) => match req.range() {
          Some(range) => {
            range.satisfies(&version.0)
              && !remaining_versions.iter().any(|v| range.satisfies(&v.0))
          }
          // A dist-tag constraint cannot be proven to exclude this version.
          None => true,
        },
        Err(_) => true,
      };
      if blocking {
        return Err(ApiError::DeleteVersionHasDependents);
      }
    }
  }

  let is_private = db
    .get_package_is_private(&scope, &package)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  // Collect the npm tarball rows before the delete cascades them away.
  let npm_tarballs = db
    .list_npm_tarballs_for_version(&scope, &package, &version)
    .await?;

  let deleted = db
    .delete_package_version(&user_id, sudo, &scope, &package, &version)
    .await?;
  if !deleted {
    return Err(SharedError::PackageVersionNotFound.into());
  }

  let v1_path = shared::s3_paths::docs_v1_path(&scope, &package, &version);
  let v2_path = shared::s3_paths::docs_v2_path(&scope, &package, &version);
  buckets.docs_bucket.delete_file(v1_path.into()).await?;
  buckets.docs_bucket.delete_file(v2_path.into()).await?;

  let path = shared::s3_paths::version_metadata(&scope, &package, &version);
  buckets.modules(is_private).delete_file(path.into()).await?;

  let path =
    shared::s3_paths::file_path_root_directory(&scope, &package, &version);
  buckets
    .modules(is_private)
    .delete_directory(path.into())
    .await?;

  for npm_tarball in npm_tarballs {
    let path = shared::s3_paths::npm_tarball_path(
      &scope,
      &package,
      &version,
      npm_tarball.revision as u32,
    );
    buckets.npm(is_private).delete_file(path.into()).await?;
  }

  upload_package_manifests(
    db,
    &buckets,
    registry_url,
    npm_url,
    cache_purge,
    &scope,
    &package,
    is_private,
  )
  .await?;

  cache_purge
    .purge(shared::s3_paths::package_api_cache_urls(
      registry_url,
      &scope,
      &package,
    ))
    .await;

  if let Some(algolia_client) = algolia_client
    && let Some((db_package, _, meta)) =
      db.get_package(&scope, &package).await?
  {
    algolia_client.upsert_package(&db_package, &meta);
  }

  Ok(
    Response::builder()
      .status(StatusCode::NO_CONTENT)
      .body(Body::empty())
      .unwrap(),
  )
}

#[instrument(
  name = "POST /api/scopes/:scope/packages/:package/versions/:version/tarball",
  skip(req),
  fields(scope, package, version)
)]
pub async fn version_tarball_handler(
  req: Request<Body>,
) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version()?;

  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap().clone();

  check_read_access(&req, db, &scope, &package).await?;

  let (task, _) = db
    .get_publishing_task_for_version(&scope, &package, &version)
    .await?;

  let path = bucket_tarball_path(task.id);
  let mut resp = buckets
    .publishing_bucket
    .bucket
    .download_response(&path)
    .await?
    .unwrap();
  resp.headers_mut().insert(
    hyper::header::CONTENT_TYPE,
    hyper::header::HeaderValue::from_static("application/gzip"),
  );

  Ok(resp)
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version/docs",
  skip(req),
  fields(scope, package, version, all_symbols, entrypoint, symbol)
)]
pub async fn get_docs_handler(
  req: Request<Body>,
) -> ApiResult<ApiPackageVersionDocs> {
  let scope = req.param_scope()?;
  let package_name = req.param_package()?;
  let version_or_latest = req.param_version_or_latest()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package_name));
  Span::current().record("version", field::display(&version_or_latest));
  let DocsQueries {
    all_symbols,
    entrypoint,
    symbol,
  } = docs_queries(&req)?;

  Span::current().record("all_symbols", field::display(&all_symbols));
  Span::current()
    .record("entrypoint", field::display(&entrypoint.unwrap_or("")));
  Span::current()
    .record("symbol", field::display(&symbol.as_deref().unwrap_or("")));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();
  let (package, repo, _) = db
    .get_package(&scope, &package_name)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package_name, package.is_private)
    .await?;

  // Docs are only served for the latest version of a package. A specific
  // version is accepted only if it is the current latest unyanked version; any
  // other version is rejected so callers fall back to the latest version.
  let version = match &version_or_latest {
    VersionOrLatest::Version(version) => {
      let latest = db
        .get_latest_unyanked_version_for_package_for_docs(&scope, &package_name)
        .await?
        .ok_or(SharedError::PackageVersionNotFound)?;
      if latest.version != *version {
        return Err(ApiError::DocsOnlyForLatestVersion);
      }
      latest
    }
    VersionOrLatest::Latest => db
      .get_latest_unyanked_version_for_package_for_docs(&scope, &package_name)
      .await?
      .ok_or(SharedError::PackageVersionNotFound)?,
  };

  let has_readme = !all_symbols
    && entrypoint.is_none()
    && symbol.is_none()
    && version.readme_path.is_some();

  let readme_fut = if has_readme {
    let s3_path = shared::s3_paths::file_path(
      &scope,
      &package_name,
      &version.version,
      version.readme_path.as_ref().unwrap(),
    )
    .into();
    let object_cache = req
      .data::<crate::object_cache::ObjectCache>()
      .unwrap()
      .clone();
    let modules_bucket = buckets.modules(package.is_private).clone();
    Either::Left(async move {
      object_cache.download(&modules_bucket, s3_path).await
    })
  } else {
    Either::Right(futures::future::ready(Ok(None)))
  };

  let registry_url = req.data::<RegistryUrl>().unwrap().0.to_string();
  let generate_ctx_cache =
    req.data::<crate::docs::GenerateCtxCache>().unwrap().clone();

  let ctx_fut = generate_ctx_cache.get(
    &scope,
    &package_name,
    &version.version,
    version_or_latest == VersionOrLatest::Latest,
    has_readme,
    &version.exports,
    repo,
    package.runtime_compat,
    &registry_url,
    buckets,
  );

  let (ctx, readme) = futures::future::try_join(
    ctx_fut.map_err(ApiError::from),
    readme_fut.map_err(ApiError::from),
  )
  .await?;
  let ctx = ctx.ok_or_else(|| {
    error!(
      "docs not found for {}/{}/{}",
      scope, package_name, version.version
    );
    SharedError::InternalServerError
  })?;

  let readme = readme.and_then(|readme| {
    std::str::from_utf8(&readme).ok().map(ToOwned::to_owned)
  });

  let docs_info = crate::docs::get_docs_info(&version.exports, entrypoint);

  if entrypoint.is_some() && docs_info.entrypoint_url.is_none() {
    return Err(ApiError::EntrypointOrSymbolNotFound);
  }

  let req = match (docs_info.entrypoint_url, symbol) {
    _ if all_symbols => DocsRequest::AllSymbols,
    (Some(entrypoint), None) => DocsRequest::File(entrypoint),
    (Some(entrypoint), Some(symbol)) => {
      DocsRequest::Symbol(entrypoint, symbol.into())
    }
    (None, Some(symbol)) => {
      if let Some(entrypoint_url) = docs_info.main_entrypoint.clone() {
        DocsRequest::Symbol(entrypoint_url, symbol.into())
      } else {
        return Err(ApiError::EntrypointOrSymbolNotFound);
      }
    }
    (None, None) => DocsRequest::Index,
  };

  let _permit = crate::docs::acquire_doc_render_permit().await;
  let docs =
    crate::docs::render_docs_html(&ctx, req, readme, package.readme_source)
      .map_err(|e| {
        error!("failed to generate docs: {}", e);
        SharedError::InternalServerError
      })?
      .ok_or(ApiError::EntrypointOrSymbolNotFound)?;

  match docs {
    GeneratedDocsOutput::Docs(docs) => Ok(ApiPackageVersionDocs::Content {
      comrak_css: Cow::Borrowed(deno_doc::html::comrak::COMRAK_STYLESHEET),
      script: Cow::Borrowed(deno_doc::html::SCRIPT_JS),
      breadcrumbs: docs.breadcrumbs,
      toc: docs.toc,
      main: docs.main.into(),
      version: ApiPackageVersion::from(version),
    }),
    GeneratedDocsOutput::Redirect(href) => {
      Ok(ApiPackageVersionDocs::Redirect { symbol: href })
    }
  }
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version/docs/search",
  skip(req),
  fields(scope, package, version, all_symbols, entrypoint, symbol)
)]
pub async fn get_docs_search_handler(
  req: Request<Body>,
) -> ApiResult<serde_json::Value> {
  let scope = req.param_scope()?;
  let package_name = req.param_package()?;
  let version_or_latest = req.param_version_or_latest()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package_name));
  Span::current().record("version", field::display(&version_or_latest));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();
  let (package, repo, _) = db
    .get_package(&scope, &package_name)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package_name, package.is_private)
    .await?;

  // Docs are only served for the latest version of a package. A specific
  // version is accepted only if it is the current latest unyanked version; any
  // other version is rejected so callers fall back to the latest version.
  let version = match &version_or_latest {
    VersionOrLatest::Version(version) => {
      let latest = db
        .get_latest_unyanked_version_for_package_for_docs(&scope, &package_name)
        .await?
        .ok_or(SharedError::PackageVersionNotFound)?;
      if latest.version != *version {
        return Err(ApiError::DocsOnlyForLatestVersion);
      }
      latest
    }
    VersionOrLatest::Latest => db
      .get_latest_unyanked_version_for_package_for_docs(&scope, &package_name)
      .await?
      .ok_or(SharedError::PackageVersionNotFound)?,
  };

  let registry_url = req.data::<RegistryUrl>().unwrap().0.to_string();
  let generate_ctx_cache =
    req.data::<crate::docs::GenerateCtxCache>().unwrap().clone();

  let ctx = generate_ctx_cache
    .get(
      &scope,
      &package_name,
      &version.version,
      version_or_latest == VersionOrLatest::Latest,
      false,
      &version.exports,
      repo,
      package.runtime_compat,
      &registry_url,
      buckets,
    )
    .await?;
  let ctx = ctx.ok_or_else(|| {
    error!(
      "docs not found for {}/{}/{}",
      scope, package_name, version.version
    );
    SharedError::InternalServerError
  })?;

  if crate::docs::all_symbols_listing_too_large(&ctx) {
    return Err(ApiError::DocsSymbolListingTooLarge);
  }

  let _permit = crate::docs::acquire_doc_render_permit().await;
  let search_index = deno_doc::html::generate_search_index(&ctx);

  Ok(search_index)
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version/docs/search_structured",
  skip(req),
  fields(scope, package, version, all_symbols, entrypoint, symbol)
)]
pub async fn get_docs_search_structured_handler(
  req: Request<Body>,
) -> ApiResult<deno_doc::html::AllSymbolsCtx> {
  let scope = req.param_scope()?;
  let package_name = req.param_package()?;
  let version_or_latest = req.param_version_or_latest()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package_name));
  Span::current().record("version", field::display(&version_or_latest));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();
  let (package, repo, _) = db
    .get_package(&scope, &package_name)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package_name, package.is_private)
    .await?;

  // Docs are only served for the latest version of a package. A specific
  // version is accepted only if it is the current latest unyanked version; any
  // other version is rejected so callers fall back to the latest version.
  let version = match &version_or_latest {
    VersionOrLatest::Version(version) => {
      let latest = db
        .get_latest_unyanked_version_for_package_for_docs(&scope, &package_name)
        .await?
        .ok_or(SharedError::PackageVersionNotFound)?;
      if latest.version != *version {
        return Err(ApiError::DocsOnlyForLatestVersion);
      }
      latest
    }
    VersionOrLatest::Latest => db
      .get_latest_unyanked_version_for_package_for_docs(&scope, &package_name)
      .await?
      .ok_or(SharedError::PackageVersionNotFound)?,
  };

  let registry_url = req.data::<RegistryUrl>().unwrap().0.to_string();
  let generate_ctx_cache =
    req.data::<crate::docs::GenerateCtxCache>().unwrap().clone();

  let ctx = generate_ctx_cache
    .get(
      &scope,
      &package_name,
      &version.version,
      version_or_latest == VersionOrLatest::Latest,
      false,
      &version.exports,
      repo,
      package.runtime_compat,
      &registry_url,
      buckets,
    )
    .await?;
  let ctx = ctx.ok_or_else(|| {
    error!(
      "docs not found for {}/{}/{}",
      scope, package_name, version.version
    );
    SharedError::InternalServerError
  })?;

  if crate::docs::all_symbols_listing_too_large(&ctx) {
    return Err(ApiError::DocsSymbolListingTooLarge);
  }

  let _permit = crate::docs::acquire_doc_render_permit().await;
  let docs = crate::docs::render_docs_html(
    &ctx,
    DocsRequest::AllSymbols,
    None,
    package.readme_source,
  )
  .map_err(|e| {
    error!("failed to generate docs: {}", e);
    SharedError::InternalServerError
  })?
  .unwrap();

  let search = match docs {
    GeneratedDocsOutput::Docs(shared::docs::GeneratedDocs {
      main: shared::docs::GeneratedDocsContent::AllSymbols(main),
      ..
    }) => main,
    _ => unreachable!(),
  };

  Ok(search)
}

const SOURCE_VIEW_MAX_BYTES: usize = 512 * 1024;

fn trim_source_view(text: &str, max_bytes: usize) -> &str {
  if text.len() <= max_bytes {
    return text;
  }
  let mut end = max_bytes;
  while !text.is_char_boundary(end) {
    end -= 1;
  }
  match text[..end].rfind('\n') {
    Some(newline) => &text[..=newline],
    None => &text[..end],
  }
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version/source",
  skip(req),
  fields(scope, package, version, path)
)]
pub async fn get_source_handler(
  req: Request<Body>,
) -> ApiResult<ApiPackageVersionSource> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version_or_latest = req.param_version_or_latest()?;
  let path = req.query("path").cloned().unwrap_or("/".to_string());

  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version_or_latest));
  Span::current().record("path", field::display(&path));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();
  let (pkg, repo, _) = db
    .get_package(&scope, &package)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package, pkg.is_private).await?;

  let maybe_version = match &version_or_latest {
    VersionOrLatest::Version(version) => {
      db.get_package_version(&scope, &package, version).await?
    }
    VersionOrLatest::Latest => {
      db.get_latest_unyanked_version_for_package(&scope, &package)
        .await?
    }
  };
  let version = maybe_version.ok_or(SharedError::PackageVersionNotFound)?;

  let file = if path == "meta.json" {
    let source_file_path = shared::s3_paths::package_metadata(&scope, &package);
    buckets
      .modules(pkg.is_private)
      .download(source_file_path.into())
      .await?
  } else if path == format!("{}_meta.json", version.version) {
    let source_file_path =
      shared::s3_paths::version_metadata(&scope, &package, &version.version);
    req
      .data::<crate::object_cache::ObjectCache>()
      .unwrap()
      .download(buckets.modules(pkg.is_private), source_file_path.into())
      .await?
  } else if path != "/" {
    let package_path = PackagePath::try_from(path.as_str()).map_err(|err| {
      let msg = format!("failed to parse path parameter 'path': {err}").into();
      SharedError::MalformedRequest { msg }
    })?;

    let source_file_path = shared::s3_paths::file_path(
      &scope,
      &package,
      &version.version,
      &package_path,
    );
    buckets
      .modules(pkg.is_private)
      .download(source_file_path.into())
      .await?
  } else {
    None
  };

  let path_buf = std::path::PathBuf::from(&path);

  let source = if let Some(file) = file {
    let size = file.len();
    let text = std::str::from_utf8(&file).ok();
    let truncated = text.is_some_and(|text| text.len() > SOURCE_VIEW_MAX_BYTES);
    let text = text.map(|text| trim_source_view(text, SOURCE_VIEW_MAX_BYTES));

    let links = match text {
      Some(text) => {
        let mut links = source_specifier_links(
          &scope,
          &package,
          &version.version,
          &path,
          text,
          buckets.modules(pkg.is_private),
          req.data::<crate::object_cache::ObjectCache>().unwrap(),
          req.data::<RegistryUrl>().unwrap().0.as_str(),
        )
        .await;
        links.retain(|link| link.range.end <= text.len());
        crate::source_links::to_utf16_ranges(text, links)
          .into_iter()
          .map(|link| ApiSourceLink {
            start: link.range.start,
            end: link.range.end,
            href: link.href,
          })
          .collect()
      }
      None => Vec::new(),
    };

    // Markdown files additionally get a rendered form so the frontend can
    // offer a GitHub-style preview next to the source.
    let rendered = if path_buf
      .extension()
      .is_some_and(|ext| matches!(&*ext.to_string_lossy(), "md" | "markdown"))
    {
      text.and_then(|md| {
        crate::docs::render_markdown_file(
          md,
          &scope,
          &package,
          &version.version,
          repo,
          path_buf.to_string_lossy().as_ref(),
        )
      })
    } else {
      None
    };

    ApiSource::File {
      size,
      content: text.map(str::to_owned),
      links,
      rendered,
      truncated,
    }
  } else {
    let files = db
      .list_package_files(&scope, &package, &version.version)
      .await?;

    let mut entries = indexmap::IndexMap::new();

    for file in files {
      let file_path = std::path::PathBuf::from(&*file.path);
      let Ok(stripped_file_path) = file_path.strip_prefix(&path_buf) else {
        continue;
      };

      let mut path_parts = stripped_file_path.iter();

      let top_entry_name = path_parts
        .next()
        .map(|m_path| m_path.to_string_lossy().to_string());

      let Some(top_entry_name) = top_entry_name else {
        continue;
      };

      let entry = entries.entry(top_entry_name.clone());
      let dir_entry = entry.or_insert_with(|| ApiSourceDirEntry {
        name: top_entry_name,
        size: 0,
        kind: if path_parts.next().is_some() {
          ApiSourceDirEntryKind::Dir
        } else {
          ApiSourceDirEntryKind::File
        },
      });

      dir_entry.size += file.size as usize;
    }

    if entries.is_empty() {
      return Err(ApiError::PackagePathNotFound);
    }

    entries.sort_by(|_a_key, a, _b_key, b| {
      a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name))
    });

    ApiSource::Dir {
      entries: entries.into_values().collect(),
    }
  };

  Ok(ApiPackageVersionSource {
    version: ApiPackageVersion::from(version),
    comrak_css: Cow::Borrowed(deno_doc::html::comrak::COMRAK_STYLESHEET),
    script: Cow::Borrowed(deno_doc::html::SCRIPT_JS),
    source,
  })
}

/// Finds the import/export specifiers of the file being viewed, so the
/// highlighter can render them as links (jsr-io/jsr#17).
///
/// The ranges come from the `moduleGraph2` recorded at publish time, so
/// nothing is re-parsed here. Links are a nicety: anything missing or
/// unreadable just yields a file view without them.
#[allow(clippy::too_many_arguments)]
async fn source_specifier_links(
  scope: &ScopeName,
  package: &PackageName,
  version: &Version,
  path: &str,
  source: &str,
  modules_bucket: &shared::s3::BucketWithQueue,
  object_cache: &crate::object_cache::ObjectCache,
  registry_url: &str,
) -> Vec<crate::source_links::SourceLink> {
  if !crate::source_links::is_module_path(path) {
    return Vec::new();
  }

  // Immutable per version and shared by every file in it, so this goes
  // through the object cache: without it each source-file view re-downloaded
  // the whole manifest just to read one module's entry.
  let metadata_path =
    shared::s3_paths::version_metadata(scope, package, version);
  let metadata = match object_cache
    .download(modules_bucket, metadata_path.into())
    .await
  {
    Ok(Some(bytes)) => {
      match serde_json::from_slice::<shared::metadata::VersionMetadata>(&bytes)
      {
        Ok(metadata) => metadata,
        Err(err) => {
          error!("failed to parse version metadata for links: {err}");
          return Vec::new();
        }
      }
    }
    Ok(None) => return Vec::new(),
    Err(err) => {
      error!("failed to download version metadata for links: {err}");
      return Vec::new();
    }
  };

  let Some(module_info) = metadata.module_graph_2.get(path) else {
    return Vec::new();
  };

  let files = metadata
    .manifest
    .keys()
    .map(|path| path.to_string())
    .collect();

  crate::source_links::specifier_links(
    module_info,
    source,
    &crate::source_links::LinkContext {
      scope,
      package,
      version,
      current_path: path,
      files: &files,
      registry_url,
    },
  )
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/diff/:old_version/:new_version",
  skip(req),
  fields(scope, package, version, all_symbols, entrypoint, symbol)
)]
pub async fn get_diff_handler(
  req: Request<Body>,
) -> ApiResult<ApiPackageVersionDocs> {
  // The diff view is disabled. Flip to `true` to re-enable it.
  const DIFF_ENABLED: bool = false;
  if !DIFF_ENABLED {
    return Err(ApiError::DiffDisabled);
  }

  let scope = req.param_scope()?;
  let package_name = req.param_package()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package_name));

  let old_version = util::param(&req, "old_version")?;
  let old_version = Version::try_from(old_version.as_str()).map_err(|err| {
    let msg =
      format!("failed to parse path parameter 'old_version': {err}").into();
    SharedError::MalformedRequest { msg }
  })?;
  Span::current().record("old_version", field::display(&old_version));

  let new_version = util::param(&req, "new_version")?;
  let new_version = Version::try_from(new_version.as_str()).map_err(|err| {
    let msg =
      format!("failed to parse path parameter 'new_version': {err}").into();
    SharedError::MalformedRequest { msg }
  })?;
  Span::current().record("new_version", field::display(&new_version));

  let DocsQueries {
    all_symbols,
    entrypoint,
    symbol,
  } = docs_queries(&req)?;
  if !all_symbols && entrypoint.is_none() {
    return Err(ApiError::DiffNoIndex);
  }

  Span::current().record("all_symbols", field::display(&all_symbols));
  Span::current()
    .record("entrypoint", field::display(&entrypoint.unwrap_or("")));
  Span::current()
    .record("symbol", field::display(&symbol.as_deref().unwrap_or("")));

  let full = req.query("full").is_some();
  Span::current().record("full", field::display(full));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();
  let (package, repo, _) = db
    .get_package(&scope, &package_name)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package_name, package.is_private)
    .await?;

  let old_version = db
    .get_package_version(&scope, &package_name, &old_version)
    .await?
    .ok_or(SharedError::PackageVersionNotFound)?;
  let new_version = db
    .get_package_version(&scope, &package_name, &new_version)
    .await?
    .ok_or(SharedError::PackageVersionNotFound)?;

  let (old_doc_nodes, new_doc_nodes) = futures::future::try_join(
    crate::docs::download_doc_nodes(
      &scope,
      &package_name,
      &old_version.version,
      buckets,
    ),
    crate::docs::download_doc_nodes(
      &scope,
      &package_name,
      &new_version.version,
      buckets,
    ),
  )
  .await?;

  let old_doc_nodes = old_doc_nodes.ok_or_else(|| {
    error!(
      "docs not found for {}/{}/{}",
      scope, package_name, old_version.version
    );
    SharedError::InternalServerError
  })?;
  let new_doc_nodes = new_doc_nodes.ok_or_else(|| {
    error!(
      "docs not found for {}/{}/{}",
      scope, package_name, new_version.version
    );
    SharedError::InternalServerError
  })?;

  // diffs are applied on top of the new version
  let new_docs_info =
    crate::docs::get_docs_info(&new_version.exports, entrypoint);

  if entrypoint.is_some() && new_docs_info.entrypoint_url.is_none() {
    return Err(ApiError::EntrypointOrSymbolNotFound);
  }

  let registry_url = req.data::<RegistryUrl>().unwrap().0.to_string();

  let docs_req = match (new_docs_info.entrypoint_url, symbol) {
    _ if all_symbols => DocsRequest::AllSymbols,
    (Some(entrypoint), None) => DocsRequest::File(entrypoint),
    (Some(entrypoint), Some(symbol)) => {
      DocsRequest::Symbol(entrypoint, symbol.into())
    }
    (None, Some(symbol)) => {
      if let Some(entrypoint_url) = new_docs_info.main_entrypoint.clone() {
        DocsRequest::Symbol(entrypoint_url, symbol.into())
      } else {
        return Err(ApiError::EntrypointOrSymbolNotFound);
      }
    }
    (None, None) => DocsRequest::Index,
  };

  let diff = deno_doc::diff::DocDiff::diff(&old_doc_nodes, &new_doc_nodes);

  let _permit = crate::docs::acquire_doc_render_permit().await;
  let ctx = crate::docs::get_generate_ctx(
    format!("/diff/{}...{}", old_version.version, new_version.version),
    new_doc_nodes,
    new_docs_info.main_entrypoint,
    new_docs_info.rewrite_map,
    scope.clone(),
    package_name.clone(),
    new_version.version.clone(),
    true,
    repo,
    false,
    package.runtime_compat,
    // diff pages don't render usage instructions at all
    false,
    registry_url,
    Some((diff, full)),
  );

  let docs =
    crate::docs::render_docs_html(&ctx, docs_req, None, package.readme_source)
      .map_err(|e| {
        error!("failed to generate docs: {}", e);
        SharedError::InternalServerError
      })?
      .ok_or(ApiError::EntrypointOrSymbolNotFound)?;

  match docs {
    GeneratedDocsOutput::Docs(docs) => Ok(ApiPackageVersionDocs::Content {
      comrak_css: Cow::Borrowed(deno_doc::html::comrak::COMRAK_STYLESHEET),
      script: Cow::Borrowed(deno_doc::html::SCRIPT_JS),
      breadcrumbs: docs.breadcrumbs,
      toc: docs.toc,
      main: docs.main.into(),
      version: ApiPackageVersion::from(new_version),
    }),
    GeneratedDocsOutput::Redirect(href) => {
      Ok(ApiPackageVersionDocs::Redirect { symbol: href })
    }
  }
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/dependents",
  skip(req),
  fields(scope, package)
)]
pub async fn list_dependents_handler(
  req: Request<Body>,
) -> ApiResult<ApiList<ApiDependent>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let (start, limit) = pagination(&req);
  let versions_per_package_limit = req
    .query("versions_per_package_limit")
    .and_then(|page| page.parse::<i64>().ok())
    .unwrap_or(10)
    .clamp(1, 10);

  let db = req.data::<Database>().unwrap();
  check_read_access(&req, db, &scope, &package).await?;

  let (total, deps) = db
    .list_package_dependents(
      &scope,
      &package,
      start,
      limit,
      versions_per_package_limit,
    )
    .await?;
  let dependents = deps.into_iter().map(ApiDependent::from).collect::<Vec<_>>();

  Ok(ApiList {
    items: dependents,
    total,
  })
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/downloads",
  skip(req),
  fields(scope, package)
)]
pub async fn get_downloads_handler(
  req: Request<Body>,
) -> ApiResult<ApiPackageDownloads> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let db = req.data::<Database>().unwrap();
  check_read_access(&req, db, &scope, &package).await?;

  let current = Utc::now();
  let start = current - chrono::Duration::days(90);

  let total_fut = async {
    db.get_package_downloads_24h(&scope, &package, start, current)
      .await
      .map_err(ApiError::from)
  };

  let recent_versions_fut = async {
    let recent_versions = db
      .list_latest_unyanked_versions_for_package(&scope, &package, 5)
      .await?;

    let data_points = db
      .get_package_versions_downloads_24h(
        &scope,
        &package,
        &recent_versions,
        start,
        current,
      )
      .await?;

    let mut data_points_by_version =
      indexmap::IndexMap::<_, Vec<_>>::with_capacity(recent_versions.len());

    for data_point in data_points {
      let version = data_point.version.clone();
      let downloads = data_points_by_version
        .entry(version)
        .or_insert_with(Vec::new);
      downloads.push(ApiDownloadDataPoint::from(data_point));
    }

    Ok::<_, ApiError>(
      data_points_by_version
        .into_iter()
        .map(|(version, data_points)| ApiPackageDownloadsRecentVersion {
          version,
          downloads: data_points,
        })
        .collect(),
    )
  };

  let (total, recent_versions) =
    futures::try_join!(total_fut, recent_versions_fut)?;

  Ok(ApiPackageDownloads {
    total: total.into_iter().map(ApiDownloadDataPoint::from).collect(),
    recent_versions,
  })
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version/dependencies",
  skip(req),
  fields(scope, package, version)
)]
pub async fn list_dependencies_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiDependency>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  let db = req.data::<Database>().unwrap();

  check_read_access(&req, db, &scope, &package).await?;

  db.get_package_version(&scope, &package, &version)
    .await?
    .ok_or(SharedError::PackageVersionNotFound)?;

  let deps = db
    .list_package_version_dependencies(&scope, &package, &version)
    .await?;
  let deps = deps
    .into_iter()
    .map(ApiDependency::from)
    .collect::<Vec<_>>();

  Ok(deps)
}

/// Upper bound on a single fallback-registry request made while building a
/// dependency graph.
///
/// Deliberately much tighter than the fallback timeout used by publish analysis,
/// which this used to share. A publish can afford to wait half a minute on a
/// degraded fallback; a page render cannot, and the probe fires once per object
/// the modules bucket does not hold — so on a fallback-hosted package the
/// registry's patience is paid for every file in the package, one after another.
const DEP_TREE_FALLBACK_REQUEST_TIMEOUT: std::time::Duration =
  std::time::Duration::from_secs(5);

/// The body handed to deno_graph for a module whose structure came from
/// metadata. It only ever reaches `Module::source`, and the one thing this
/// endpoint reads off a source is its length — which [`MetadataSizes`] has.
///
/// Wasm is the exception: deno_graph runs wasm bytes through `wasm_module_to_dts`
/// and an empty body would error the module out of the graph, so it gets the
/// minimum valid wasm module instead. That leaves the module in the graph and
/// costs nothing, because `build_module_info` drops `Module::Wasm` anyway.
fn stub_module_body(specifier: &ModuleSpecifier) -> Arc<[u8]> {
  if MediaType::from_specifier(specifier) == MediaType::Wasm {
    Arc::new([
      0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x0A, 0x01, 0x00,
    ])
  } else {
    Arc::new([])
  }
}

/// Cache for the metadata documents a dependency graph is built from.
///
/// A build is now almost entirely `meta.json` and `<version>_meta.json` reads,
/// and it walks them a level at a time: a package's dependencies aren't known
/// until its metadata arrives, so the endpoint's latency is round trips to the
/// modules bucket, in series, two per level of the dependency tree. The bucket
/// is in a different cloud from the API, so each of those is an internet round
/// trip.
///
/// Across builds they are overwhelmingly the same documents — the handful of
/// packages nearly every dependency tree bottoms out in. Over a sweep of 419
/// packages, 56% of these reads were repeats, and `@std/path/meta.json` alone
/// was read by one build in seven. Holding them here takes the repeats off the
/// critical path entirely.
#[derive(Clone)]
pub struct RegistryMetadataCache {
  /// `<version>_meta.json`. Published once and never rewritten (it goes up with
  /// `CACHE_CONTROL_IMMUTABLE`), so the only reason to expire it is to give the
  /// memory back.
  version: moka::sync::Cache<Arc<str>, Arc<[u8]>>,
  /// `meta.json`, the package's version list. Rewritten by every publish, and
  /// it decides which version a `jsr:` range resolves to — so it is held only
  /// briefly, and a newly published version starts being picked up within
  /// [`PACKAGE_METADATA_TTL`].
  package: moka::sync::Cache<Arc<str>, Arc<[u8]>>,
}

/// Ceiling on the metadata held in memory. Documents average ~12KB, so this is
/// room for a few thousand of them — far more than the popular tail that
/// actually repeats.
const REGISTRY_METADATA_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a package's version list may be served from memory. This is the
/// delay before a `jsr:` range in some other package starts resolving to a
/// newly published version.
const PACKAGE_METADATA_TTL: std::time::Duration =
  std::time::Duration::from_secs(60);

/// How long a version's metadata is held. The document itself never changes, so
/// this is not about staleness but about deletion: a staff version delete
/// removes it from the bucket and purges the CDN, and this cache is per instance
/// so no purge can reach it. Keeping the window short bounds how long a deleted
/// version can still appear in a graph. Anything read more than once in this
/// window — which is every package a dependency tree bottoms out in — still
/// stays warm.
const VERSION_METADATA_TTL: std::time::Duration =
  std::time::Duration::from_secs(5 * 60);

impl RegistryMetadataCache {
  pub fn new() -> Self {
    fn build(
      ttl: std::time::Duration,
    ) -> moka::sync::Cache<Arc<str>, Arc<[u8]>> {
      moka::sync::Cache::builder()
        .max_capacity(REGISTRY_METADATA_CACHE_BYTES)
        .weigher(|_key: &Arc<str>, value: &Arc<[u8]>| {
          value.len().try_into().unwrap_or(u32::MAX)
        })
        .time_to_live(ttl)
        .build()
    }
    Self {
      version: build(VERSION_METADATA_TTL),
      package: build(PACKAGE_METADATA_TTL),
    }
  }

  /// Read a metadata document, from memory if it is there.
  ///
  /// Only a document the bucket actually holds is cached. A miss falls through
  /// to the caller unrecorded, so the fallback-registry probe still runs on
  /// every request for a package this registry doesn't have, and a package that
  /// gets published later isn't pinned as missing.
  async fn get_or_download(
    &self,
    kind: MetadataKind,
    path: Arc<str>,
    bucket: &shared::s3::BucketWithQueue,
  ) -> Result<Option<Arc<[u8]>>, shared::s3::S3Error> {
    let cache = match kind {
      MetadataKind::Version => &self.version,
      MetadataKind::Package => &self.package,
    };
    if let Some(hit) = cache.get(&path) {
      return Ok(Some(hit));
    }
    let bytes = bucket
      .download(path.clone())
      .await?
      .map(|bytes| Arc::<[u8]>::from(&*bytes));
    if let Some(bytes) = &bytes {
      cache.insert(path, bytes.clone());
    }
    Ok(bytes)
  }
}

impl Default for RegistryMetadataCache {
  fn default() -> Self {
    Self::new()
  }
}

/// Which of the two metadata documents a registry path is, if either.
#[derive(Clone, Copy)]
enum MetadataKind {
  /// `<version>_meta.json`
  Version,
  /// `meta.json`
  Package,
}

impl MetadataKind {
  /// Classify a path *within a package*, i.e. what `JSR_DEP_PATH_RE` captures
  /// after the scope and name. Anything else is one of the package's files.
  fn of(path: &str) -> Option<Self> {
    if path.ends_with("_meta.json") {
      Some(Self::Version)
    } else if path.ends_with("/meta.json") {
      Some(Self::Package)
    } else {
      None
    }
  }
}

/// Sizes of the files a dependency graph can report without downloading them,
/// keyed by `@scope/name@version/path`.
///
/// Filled in as the loader reads each dependency's `<version>_meta.json`, and
/// only for files that version's `moduleGraph2` also describes — those are
/// exactly the files deno_graph builds from metadata, so a size here means the
/// file's bytes are needed for nothing at all.
type MetadataSizes = Arc<tokio::sync::Mutex<HashMap<String, u64>>>;

fn metadata_size_key(
  scope: &str,
  package: &str,
  version: &str,
  path: &str,
) -> String {
  format!("@{scope}/{package}@{version}{path}")
}

struct DepTreeLoader {
  scope: ScopeName,
  package: PackageName,
  version: shared::ids::Version,
  /// The bucket holding the root package's own files (the private modules
  /// bucket for a private package).
  bucket: shared::s3::BucketWithQueue,
  /// The public modules bucket, used to resolve dependency files — deps of a
  /// private package still live in the public bucket.
  deps_bucket: shared::s3::BucketWithQueue,
  private_deps: Option<PrivateDeps>,
  exports: Arc<tokio::sync::Mutex<IndexMap<String, IndexMap<String, String>>>>,
  registry_url: Url,
  fallback_registry_url: Option<Url>,
  fallback_packages: Arc<tokio::sync::Mutex<HashSet<String>>>,
  /// `moduleGraph2` of the package being viewed. Its own modules are `file:`
  /// specifiers, so they get none of deno_graph's `jsr:` metadata handling —
  /// this is what lets [`DepTreeAnalyzer`] describe them without a parse, and
  /// the loader serve them without a download.
  root_module_info: Arc<HashMap<String, ModuleInfo>>,
  metadata_sizes: MetadataSizes,
  metadata_cache: RegistryMetadataCache,
  transient_failure: Arc<AtomicBool>,
}

impl DepTreeLoader {
  fn load_inner(
    &self,
    specifier: &ModuleSpecifier,
  ) -> deno_graph::source::LoadFuture {
    use futures::FutureExt;
    let specifier = specifier.clone();

    match specifier.scheme() {
      "file" => {
        let Ok(path) = PackagePath::new(specifier.path().to_string()) else {
          return async move { Ok(None) }.boxed();
        };

        let scope = self.scope.clone();
        let package = self.package.clone();
        let version = self.version.clone();
        let bucket = self.bucket.clone();
        let transient_failure = self.transient_failure.clone();

        async move {
          let Some(bytes) = bucket
            .download(
              shared::s3_paths::file_path(&scope, &package, &version, &path)
                .into(),
            )
            .await
            .map_err(|e| {
              transient_failure.store(true, Ordering::Relaxed);
              LoadError::Other(Arc::new(JsErrorBox::from_err(e)))
            })?
          else {
            return Ok(None);
          };

          Ok(Some(deno_graph::source::LoadResponse::Module {
            content: Arc::from(&*bytes),
            mtime: None,
            specifier: specifier.clone(),
            maybe_headers: None,
          }))
        }
        .boxed()
      }
      "http" | "https" => {
        let bucket = self.deps_bucket.clone();
        let private_deps = self.private_deps.clone();
        let exports = self.exports.clone();
        let registry_url = self.registry_url.clone();
        let fallback_registry_url = self.fallback_registry_url.clone();
        let fallback_packages = self.fallback_packages.clone();
        let metadata_sizes = self.metadata_sizes.clone();
        let metadata_cache = self.metadata_cache.clone();
        let transient_failure = self.transient_failure.clone();

        async move {
          let Some(jsr_matches) = specifier
            .as_str()
            .strip_prefix(registry_url.as_str())
            .filter(|rest| rest.starts_with('@'))
            .and_then(|_| JSR_DEP_PATH_RE.captures(specifier.path()))
          else {
            return Ok(None);
          };

          let scope = jsr_matches.name("scope").unwrap();
          let package = jsr_matches.name("package").unwrap();
          let version = jsr_matches.name("version");
          let path = jsr_matches.name("path").unwrap();

          // deno_graph already built this module from the `moduleGraph2` in the
          // package's `<version>_meta.json` and is asking for the bytes only to
          // fill in `Module::source`. We recorded its size off the same
          // metadata, so there is nothing left to fetch.
          if let Some(version) = &version
            && metadata_sizes
              .lock()
              .await
              .contains_key(&metadata_size_key(
                scope.as_str(),
                package.as_str(),
                version.as_str(),
                path.as_str(),
              ))
          {
            return Ok(Some(deno_graph::source::LoadResponse::Module {
              content: stub_module_body(&specifier),
              mtime: None,
              specifier: specifier.clone(),
              maybe_headers: None,
            }));
          }

          let full_path: Arc<str> = format!(
            "@{}/{}/{}{}",
            scope.as_str(),
            package.as_str(),
            version
              .as_ref()
              .map(|version| version.as_str())
              .unwrap_or_default(),
            if path.as_str().starts_with('/') && version.is_none() {
              &path.as_str()[1..]
            } else {
              path.as_str()
            }
          )
          .into();

          // The two metadata documents are what every dependency tree is
          // walked through, and the popular ones are read by a large share of
          // all builds, so they are served from memory where possible. A
          // package's own files are read at most once per build and are not
          // worth holding.
          let mut bytes = match MetadataKind::of(path.as_str()) {
            Some(kind) => {
              metadata_cache
                .get_or_download(kind, full_path.clone(), &bucket)
                .await
            }
            None => bucket
              .download(full_path.clone())
              .await
              .map(|bytes| bytes.map(|bytes| Arc::<[u8]>::from(&*bytes))),
          }
          .map_err(|e| {
            transient_failure.store(true, Ordering::Relaxed);
            LoadError::Other(Arc::new(JsErrorBox::from_err(e)))
          })?;

          let package_id = format!("@{}/{}", scope.as_str(), package.as_str());
          if bytes.is_none()
            && let Some(private_deps) = &private_deps
            && private_deps.packages.contains(&package_id)
          {
            bytes = private_deps
              .bucket
              .download(full_path.clone())
              .await
              .map_err(|e| {
                transient_failure.store(true, Ordering::Relaxed);
                LoadError::Other(Arc::new(JsErrorBox::from_err(e)))
              })?
              .map(|bytes| Arc::<[u8]>::from(&*bytes));
          }

          let mut from_fallback = false;

          if bytes.is_none()
            && let Some(fallback_url) = &fallback_registry_url
          {
            // `registry_url` is a prefix of `specifier` (the graph was built
            // against it), so the single replacement swaps the origin and
            // leaves any later occurrence inside the path alone. If the prefix
            // unexpectedly doesn't match, skip the fallback entirely — the
            // alternative would be re-fetching the primary registry's own URL
            // and mislabeling the result as fallback-hosted.
            if specifier.as_str().starts_with(registry_url.as_str()) {
              let fallback_specifier = specifier.as_str().replacen(
                registry_url.as_str(),
                fallback_url.as_str(),
                1,
              );

              let response = crate::util::shared_http_client()
                .get(&fallback_specifier)
                .timeout(DEP_TREE_FALLBACK_REQUEST_TIMEOUT)
                .fetch()
                .await;
              match response {
                Ok(response) if response.status().is_success() => {
                  // Only a fully-read body counts as served by the fallback: a
                  // mid-body failure must not taint the package as
                  // fallback-hosted below.
                  match response.bytes().await {
                    Ok(body) => {
                      bytes = Some(Arc::from(&*body));
                      from_fallback = true;
                    }
                    Err(_) => transient_failure.store(true, Ordering::Relaxed),
                  }
                }
                Ok(response)
                  if response.status().is_server_error()
                    || response.status() == StatusCode::TOO_MANY_REQUESTS =>
                {
                  transient_failure.store(true, Ordering::Relaxed)
                }
                Ok(_) => {}
                Err(_) => transient_failure.store(true, Ordering::Relaxed),
              }
            } else {
              tracing::warn!(
                "registry url {registry_url} is not a prefix of module specifier {specifier}; skipping fallback registry"
              );
            }
          }

          if from_fallback {
            // Tainting is per package, not per file: a single file served by
            // the fallback means this registry does not hold the package, so
            // the whole package is presented as living on the fallback. Files
            // of one package can therefore come from both registries within a
            // graph — the link tells the reader where the package lives, not
            // which bytes came from where.
            fallback_packages.lock().await.insert(package_id);
          }

          let Some(bytes) = bytes else {
            return Ok(None);
          };

          if version.is_none()
            && let Some(captures) = JSR_DEP_META_RE.captures(path.as_str())
          {
            let version = captures.name("version").unwrap();
            // The bytes may have come from the fallback registry over HTTP, so
            // a parse failure is a load error, not a programmer error.
            let meta = serde_json::from_slice::<DepVersionMetadata>(&bytes)
              .map_err(|e| {
                LoadError::Other(Arc::new(JsErrorBox::from_err(e)))
              })?;
            let module_paths = meta
              .module_graph_2
              .or(meta.module_graph_1)
              .unwrap_or_default();

            // Record what this metadata lets us answer without ever fetching
            // the files it describes: their sizes. Restricted to files
            // `moduleGraph2` also covers, because those are the ones deno_graph
            // will build from metadata — anything else still needs its source
            // parsed, and so still needs downloading.
            let mut sizes = metadata_sizes.lock().await;
            for (path, entry) in &meta.manifest {
              if module_paths.contains_key(path) {
                sizes.insert(
                  metadata_size_key(
                    scope.as_str(),
                    package.as_str(),
                    version.as_str(),
                    path,
                  ),
                  entry.size,
                );
              }
            }
            drop(sizes);

            let mut lock = exports.lock().await;
            lock.insert(
              format!(
                "@{}/{}@{}",
                scope.as_str(),
                package.as_str(),
                version.as_str()
              ),
              meta.exports,
            );
          }

          Ok(Some(deno_graph::source::LoadResponse::Module {
            content: bytes,
            mtime: None,
            specifier: specifier.clone(),
            maybe_headers: None,
          }))
        }
        .boxed()
      }
      "jsr" => unreachable!("{specifier}"),
      // TODO(@crowlKats): handle npm specifiers
      "npm" | "node" | "bun" | "virtual" | "cloudflare" => async move {
        Ok(Some(deno_graph::source::LoadResponse::External {
          specifier: specifier.clone(),
        }))
      }
      .boxed(),
      _ => async move { Ok(None) }.boxed(),
    }
  }
}

impl deno_graph::source::Loader for DepTreeLoader {
  fn load(
    &self,
    specifier: &ModuleSpecifier,
    options: LoadOptions,
  ) -> deno_graph::source::LoadFuture {
    use futures::FutureExt;

    // `CacheSetting::Only` asks whether we already have this module's source at
    // hand. We never do — every load is a bucket round trip — and the loader
    // contract is to answer `Ok(None)` in that case. Answering it makes
    // deno_graph build the module from the `moduleGraph2` entry already in the
    // package's `<version>_meta.json` (which it has fetched anyway, to resolve
    // the `jsr:` specifier) rather than downloading and parsing the file to
    // rediscover dependencies we recorded when the file was published.
    //
    // That is what made this endpoint slow: the walk could only advance one
    // module at a time, because a module's dependencies were unknown until its
    // source came back and went through swc. Off the metadata, a package's
    // whole internal structure arrives in one object.
    if options.cache_setting == deno_graph::source::CacheSetting::Only {
      return async { Ok(None) }.boxed();
    }

    // The package being viewed. Its modules are `file:` specifiers, outside
    // deno_graph's `jsr:` handling, so the same saving has to be made here: its
    // `moduleGraph2` describes this module, [`DepTreeAnalyzer`] will hand that
    // description back without parsing, and the size comes from the manifest
    // beside it — so the source is dead weight.
    if specifier.scheme() == "file"
      && self.root_module_info.contains_key(specifier.path())
    {
      let specifier = specifier.clone();
      return async move {
        Ok(Some(deno_graph::source::LoadResponse::Module {
          content: stub_module_body(&specifier),
          mtime: None,
          specifier,
          maybe_headers: None,
        }))
      }
      .boxed();
    }

    self.load_inner(specifier)
  }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DepVersionMetadata {
  manifest: HashMap<String, DepManifestEntry>,
  #[serde(default)]
  module_graph_2: Option<HashMap<String, serde::de::IgnoredAny>>,
  #[serde(default)]
  module_graph_1: Option<HashMap<String, serde::de::IgnoredAny>>,
  exports: IndexMap<String, String>,
}

#[derive(Deserialize)]
struct DepManifestEntry {
  size: u64,
}

#[cfg(target_arch = "wasm32")]
struct DepTreeExecutor;

#[cfg(target_arch = "wasm32")]
impl deno_graph::Executor for DepTreeExecutor {
  fn execute(
    &self,
    fut: std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
  ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>> {
    use futures::FutureExt;
    let handle =
      tokio::spawn(shared::worker_js::AssertSend(fut.in_current_span()));
    async move {
      let _ = handle.await;
    }
    .boxed_local()
  }
}

struct DepTreeJsrUrlProvider(Url);

impl JsrUrlProvider for DepTreeJsrUrlProvider {
  fn url(&self) -> &Url {
    &self.0
  }
}

/// Analyzer for the dependency graph endpoint.
///
/// Nothing published by this registry should reach the parser at all: every
/// dependency is built from its own `moduleGraph2` by deno_graph, and the
/// package being viewed is built from `root_module_info` here. What is left is
/// the fallback registry, and packages old enough that their metadata predates
/// `moduleGraph2` — those still get parsed, as before.
///
/// Unlike the publish analysis's module analyzer this keeps nothing: the endpoint
/// reads dependencies, size and media type off the graph and never looks at a
/// [`deno_ast::ParsedSource`], so retaining every parse for the life of the
/// request only cost memory.
struct DepTreeAnalyzer {
  root_module_info: Arc<HashMap<String, ModuleInfo>>,
}

/// Every module parsed while building a dependency graph — that is, every
/// module whose dependencies could not be read off published metadata.
/// Recorded by specifier rather than counted so that tests running in parallel
/// don't see each other's entries.
///
/// The saving is invisible in the endpoint's output — the graph is identical
/// either way — so without this nothing would notice a drift back to
/// downloading and parsing every module of every package in the graph.
#[cfg(test)]
static MODULES_PARSED: std::sync::Mutex<Vec<String>> =
  std::sync::Mutex::new(Vec::new());

#[async_trait::async_trait(?Send)]
impl deno_graph::analysis::ModuleAnalyzer for DepTreeAnalyzer {
  async fn analyze(
    &self,
    specifier: &ModuleSpecifier,
    source: Arc<str>,
    media_type: MediaType,
  ) -> Result<ModuleInfo, JsErrorBox> {
    if specifier.scheme() == "file"
      && let Some(info) = self.root_module_info.get(specifier.path())
    {
      return Ok(info.clone());
    }

    #[cfg(test)]
    MODULES_PARSED.lock().unwrap().push(specifier.to_string());

    ParserModuleAnalyzer::new(&ModuleParser)
      .analyze(specifier, source, media_type)
      .await
  }
}

lazy_static::lazy_static! {
  static ref JSR_DEP_PATH_RE: Regex = Regex::new(r"/@(?<scope>.+?)/(?<package>.+?)(?:/(?<version>.+?))?(?<path>/.+)").unwrap();
  static ref JSR_DEP_META_RE: Regex = Regex::new(r"/(?<version>.+?)_meta.json").unwrap();
}

// We have to spawn another tokio runtime, because
// `deno_graph::ModuleGraph::build` is not thread-safe.
/// Where a dependency graph reads the registry from.
struct DepTreeRegistry {
  url: Url,
  fallback_url: Option<Url>,
  bucket: shared::s3::BucketWithQueue,
  deps_bucket: shared::s3::BucketWithQueue,
  private_deps: Option<PrivateDeps>,
  metadata_cache: RegistryMetadataCache,
}

#[derive(Clone)]
struct PrivateDeps {
  bucket: shared::s3::BucketWithQueue,
  packages: Arc<HashSet<String>>,
}

#[allow(clippy::result_large_err)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::main(flavor = "current_thread"))]
async fn analyze_deps_tree(
  registry: DepTreeRegistry,
  scope: ScopeName,
  package: PackageName,
  version: shared::ids::Version,
  version_meta: VersionMetadata,
) -> Result<
  IndexMap<DependencyKind, DependencyInfo>,
  deno_graph::ModuleGraphError,
> {
  let DepTreeRegistry {
    url: registry_url,
    fallback_url: fallback_registry_url,
    bucket,
    deps_bucket,
    private_deps,
    metadata_cache,
  } = registry;
  let VersionMetadata {
    exports,
    manifest: root_manifest,
    module_graph_2: root_module_info,
  } = version_meta;
  let root_sizes = root_manifest
    .into_iter()
    .map(|(path, entry)| (path.to_string(), entry.size as u64))
    .collect::<HashMap<_, _>>();
  // Only keep the modules whose size is also recorded: answering one from
  // metadata means its source is never fetched, so a module described here but
  // missing from the manifest would be reported with no size at all. The two
  // are written together at publish time, so this drops nothing in practice —
  // it just makes "described here" and "measurable" the same set.
  let root_module_info = Arc::new(
    root_module_info
      .into_iter()
      .filter(|(path, _)| root_sizes.contains_key(path))
      .collect::<HashMap<_, _>>(),
  );

  let roots = exports
    .values()
    .map(|path| Url::parse(&format!("file://{}", path)).unwrap())
    .collect::<Vec<_>>();

  let member = WorkspaceMember {
    base: Url::parse("file:///").unwrap(),
    name: StackString::from_string(format!("@{}/{}", scope, package)),
    version: Some(version.0.clone()),
    exports: exports.clone(),
  };

  let module_analyzer = DepTreeAnalyzer {
    root_module_info: root_module_info.clone(),
  };
  let mut graph = deno_graph::ModuleGraph::new(GraphKind::All);
  let loader = DepTreeLoader {
    scope,
    package,
    version,
    bucket,
    deps_bucket,
    private_deps,
    exports: Default::default(),
    registry_url: registry_url.clone(),
    fallback_registry_url: fallback_registry_url.clone(),
    fallback_packages: Default::default(),
    root_module_info,
    metadata_sizes: Default::default(),
    metadata_cache,
    transient_failure: Default::default(),
  };
  graph
    .build(
      roots.clone(),
      vec![],
      &loader,
      BuildOptions {
        is_dynamic: false,
        module_analyzer: &module_analyzer,
        // todo: use the data in the package for the file system
        file_system: &NullFileSystem,
        jsr_url_provider: &DepTreeJsrUrlProvider(registry_url.clone()),
        jsr_version_resolver: Default::default(),
        passthrough_jsr_specifiers: false,
        resolver: Some(&JsrResolver { member }),
        npm_resolver: None,
        reporter: None,
        #[cfg(target_arch = "wasm32")]
        executor: &DepTreeExecutor,
        #[cfg(not(target_arch = "wasm32"))]
        executor: Default::default(),
        locker: None,
        skip_dynamic_deps: false,
        module_info_cacher: Default::default(),
        unstable_bytes_imports: false,
        jsr_metadata_store: None,

        unstable_css_imports: false,
        unstable_config_imports: false,
        prefer_cached_jsr_versions: false,
      },
    )
    .await;
  if loader.transient_failure.load(Ordering::Relaxed) {
    graph.valid()?;
  }

  let mut index = 0;
  let mut dependencies = Default::default();

  let exports_by_identifier = std::mem::take(&mut *loader.exports.lock().await)
    .into_iter()
    .map(|(p, exports)| {
      // flips export keys->filepaths mapping, and removes leading . in filepaths
      // and leading ./ in keys if the key is not the main entrypoint
      let reversed_exports = exports
        .into_iter()
        .map(|(k, v)| {
          (
            v[1..].to_string(),
            if k == "." { k } else { k[2..].to_string() },
          )
        })
        .collect::<IndexMap<_, _>>();

      (p, reversed_exports)
    })
    .collect();

  let fallback_packages_set =
    std::mem::take(&mut *loader.fallback_packages.lock().await);
  let metadata_sizes = std::mem::take(&mut *loader.metadata_sizes.lock().await);

  let mut collector = GraphDependencyCollector {
    graph: &graph,
    dependencies: &mut dependencies,
    exports: &exports_by_identifier,
    id_index: &mut index,
    visited: Default::default(),
    fallback_registry_url: fallback_registry_url.as_ref(),
    fallback_packages: &fallback_packages_set,
    root_sizes: &root_sizes,
    metadata_sizes: &metadata_sizes,
  };
  for root in &roots {
    collector.collect_root(root);
  }

  Ok(dependencies)
}

struct GraphDependencyCollector<'a> {
  graph: &'a deno_graph::ModuleGraph,
  dependencies: &'a mut IndexMap<DependencyKind, DependencyInfo>,
  exports: &'a IndexMap<String, IndexMap<String, String>>,
  id_index: &'a mut usize,
  visited: IndexSet<DependencyKind>,
  fallback_registry_url: Option<&'a Url>,
  fallback_packages: &'a HashSet<String>,
  /// Sizes of the viewed package's files, by path, and of every dependency's
  /// files, by [`metadata_size_key`]. A module the loader answered from
  /// metadata has no source to measure, so its size comes from here; anything
  /// missing was loaded for real and is measured off the module as before.
  root_sizes: &'a HashMap<String, u64>,
  metadata_sizes: &'a HashMap<String, u64>,
}

impl GraphDependencyCollector<'_> {
  /// Walk one entrypoint, adding what it reaches to the shared node map.
  ///
  /// `visited` is per entrypoint, not shared: it only breaks cycles within a
  /// walk. Nodes are deduplicated across entrypoints by `dependencies`, which
  /// every walk adds to.
  pub fn collect_root(&mut self, root: &ModuleSpecifier) {
    self.visited = Default::default();
    match self.graph.try_get(root) {
      Ok(Some(module)) => {
        self.build_module_info(module);
      }
      Err(err) => {
        self.build_error_info(err.to_string());
      }
      Ok(None) => {}
    }
  }

  fn build_error_info(&mut self, error: String) -> usize {
    let dependency = DependencyKind::Error { error };
    if let Some(info) = self.dependencies.get(&dependency) {
      return info.id;
    }
    let id = *self.id_index;
    *self.id_index += 1;
    self.dependencies.insert(
      dependency,
      DependencyInfo {
        id,
        children: Default::default(),
        size: None,
        media_type: None,
      },
    );
    id
  }

  fn build_module_info(&mut self, module: &Module) -> Option<usize> {
    let specifier = module.specifier();

    // `published_size` is the size as published, for the modules the loader
    // answered out of metadata rather than downloading — their `Module::source`
    // is a stub, so there is nothing to measure.
    let (dependency, published_size) = match module {
      Module::Js(_) | Module::Json(_) => {
        if specifier.scheme() == "file" {
          (
            DependencyKind::Root {
              path: specifier.path().to_string(),
            },
            self.root_sizes.get(specifier.path()).copied(),
          )
        } else if let Some(jsr_matches) =
          JSR_DEP_PATH_RE.captures(specifier.as_str())
          && let Some(version) = jsr_matches.name("version")
        {
          let scope = jsr_matches.name("scope").unwrap();
          let package = jsr_matches.name("package").unwrap();
          let path = jsr_matches.name("path").unwrap();

          let identifier = format!(
            "@{}/{}@{}",
            scope.as_str(),
            package.as_str(),
            version.as_str()
          );

          let entrypoint = if let Some(entrypoint) = self
            .exports
            .get(&identifier)
            .and_then(|exports| exports.get(path.as_str()))
          {
            JsrEntrypoint::Entrypoint(entrypoint.to_string())
          } else {
            JsrEntrypoint::Path(path.as_str().to_string())
          };

          // Check if this package was loaded from the fallback registry
          let package_id = format!("@{}/{}", scope.as_str(), package.as_str());
          let fallback_url = if self.fallback_packages.contains(&package_id) {
            self.fallback_registry_url.map(|url| url.to_string())
          } else {
            None
          };

          (
            DependencyKind::Jsr {
              scope: scope.as_str().to_string(),
              package: package.as_str().to_string(),
              version: version.as_str().to_string(),
              entrypoint,
              fallback_url,
            },
            self
              .metadata_sizes
              .get(&metadata_size_key(
                scope.as_str(),
                package.as_str(),
                version.as_str(),
                path.as_str(),
              ))
              .copied(),
          )
        } else {
          return Some(
            self
              .build_error_info(format!("Unsupported module \"{specifier}\"")),
          );
        }
      }
      Module::Wasm(_)
      | Module::Npm(_)
      | Module::Node(_)
      | Module::External(_) => {
        return None;
      }
    };

    if self.visited.contains(&dependency) {
      return self.dependencies.get(&dependency).map(|dep| dep.id);
    } else {
      self.visited.insert(dependency.clone());
    }

    if let Some(info) = self.dependencies.get(&dependency) {
      Some(info.id)
    } else {
      let maybe_size = published_size.or_else(|| match module {
        Module::Js(js) => Some(js.size() as u64),
        Module::Json(json) => Some(json.size() as u64),
        Module::Wasm(_)
        | Module::Node(_)
        | Module::Npm(_)
        | Module::External(_) => None,
      });

      let media_type = match module {
        Module::Js(js) => Some(js.media_type),
        Module::Json(json) => Some(json.media_type),
        Module::Wasm(_)
        | Module::Npm(_)
        | Module::Node(_)
        | Module::External(_) => None,
      };

      let id = *self.id_index;
      *self.id_index += 1;

      let mut children = IndexSet::new();
      match module {
        Module::Js(module) => {
          if let Some(types_dep) = &module.maybe_types_dependency
            && let Some(child) = self.build_resolved_info(&types_dep.dependency)
          {
            children.insert(child);
          }
          for dep in module.dependencies.values() {
            if !dep.maybe_code.is_none()
              && let Some(child) = self.build_resolved_info(&dep.maybe_code)
            {
              children.insert(child);
            }
            if !dep.maybe_type.is_none()
              && let Some(child) = self.build_resolved_info(&dep.maybe_type)
            {
              children.insert(child);
            }
          }
        }
        Module::Json(_)
        | Module::Wasm(_)
        | Module::Npm(_)
        | Module::Node(_)
        | Module::External(_) => {}
      }

      self.dependencies.insert(
        dependency,
        DependencyInfo {
          id,
          children,
          size: maybe_size,
          media_type,
        },
      );

      Some(id)
    }
  }

  fn build_resolved_info(&mut self, resolution: &Resolution) -> Option<usize> {
    match resolution {
      Resolution::Ok(resolved) => {
        let specifier = &resolved.specifier;
        let resolved_specifier = self.graph.resolve(specifier);
        match self.graph.try_get(resolved_specifier) {
          Ok(Some(module)) => self.build_module_info(module),
          Err(err) => Some(self.build_error_info(err.to_string())),
          Ok(None) => None,
        }
      }
      Resolution::Err(err) => Some(self.build_error_info(err.to_string())),
      Resolution::None => None,
    }
  }
}

#[derive(Serialize, Deserialize, Hash, Debug, Clone, Eq, PartialEq)]
#[serde(rename_all = "camelCase", tag = "type", content = "value")]
pub enum JsrEntrypoint {
  Entrypoint(String),
  Path(String),
}

#[derive(Serialize, Deserialize, Hash, Debug, Clone, Eq, PartialEq)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum DependencyKind {
  #[serde(rename_all = "camelCase")]
  Jsr {
    scope: String,
    package: String,
    version: String,
    entrypoint: JsrEntrypoint,
    fallback_url: Option<String>,
  },
  Npm {
    package: String,
  },
  Root {
    path: String,
  },
  Error {
    error: String,
  },
}

#[derive(Debug, Eq, PartialEq)]
pub struct DependencyInfo {
  pub id: usize,
  pub children: IndexSet<usize>,
  pub size: Option<u64>,
  pub media_type: Option<MediaType>,
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/versions/:version/dependencies/graph",
  skip(req),
  fields(scope, package, version)
)]
pub async fn get_dependencies_graph_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiDependencyGraphItem>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  let version = req.param_version()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));
  Span::current().record("version", field::display(&version));

  let buckets = req.data::<Buckets>().unwrap().clone();
  let metadata_cache = req.data::<RegistryMetadataCache>().unwrap().clone();

  // Through the same cache the graph build uses: this is a `<version>_meta.json`
  // like any other, and it is the document the whole build hangs off, so a
  // request for a package that is being looked at at all reaches the bucket
  // zero times.
  let s3_path: Arc<str> =
    shared::s3_paths::version_metadata(&scope, &package, &version).into();
  let (version_meta, root_bucket, private_deps) = match metadata_cache
    .get_or_download(
      MetadataKind::Version,
      s3_path.clone(),
      &buckets.modules_bucket,
    )
    .await?
  {
    Some(version_meta) => (version_meta, buckets.modules_bucket.clone(), None),
    None => {
      let db = req.data::<Database>().unwrap();
      let is_private = check_read_access(&req, db, &scope, &package).await?;
      if !is_private {
        return Err(SharedError::PackageVersionNotFound.into());
      }
      let version_meta = buckets
        .modules_private_bucket
        .download(s3_path)
        .await?
        .ok_or(SharedError::PackageVersionNotFound)?;
      let private_packages = db.list_private_package_names(&scope).await?;
      let packages = req
        .iam()
        .readable_private_packages(&scope, &private_packages)
        .await
        .into_iter()
        .map(|name| format!("@{scope}/{name}"))
        .collect();
      (
        Arc::<[u8]>::from(&*version_meta),
        buckets.modules_private_bucket.clone(),
        Some(PrivateDeps {
          bucket: buckets.modules_private_bucket.clone(),
          packages: Arc::new(packages),
        }),
      )
    }
  };
  let version_meta = serde_json::from_slice::<VersionMetadata>(&version_meta)?;

  let registry_url = req.data::<RegistryUrl>().unwrap().0.clone();
  let fallback_registry_url =
    req.data::<FallbackRegistryUrl>().unwrap().0.clone();

  #[allow(clippy::result_large_err)]
  let deps = crate::util::spawn_blocking(|| {
    analyze_deps_tree(
      DepTreeRegistry {
        url: registry_url,
        fallback_url: fallback_registry_url,
        bucket: root_bucket,
        deps_bucket: buckets.modules_bucket,
        private_deps,
        metadata_cache,
      },
      scope,
      package,
      version,
      version_meta,
    )
  })
  .await
  .map_err(|err| {
    tracing::error!("dependency graph task panicked: {err:?}");
    ApiError::InternalServerError
  })?
  .map_err(|err| {
    tracing::error!("failed to build dependency graph: {err}");
    ApiError::InternalServerError
  })?;

  let api_deps = deps
    .into_iter()
    .map(ApiDependencyGraphItem::from)
    .collect::<Vec<_>>();

  Ok(api_deps)
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/publishing_tasks",
  skip(req),
  fields(scope, package)
)]
pub async fn list_publishing_tasks_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiPublishingTask>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let db = req.data::<Database>().unwrap();

  let iam = req.iam();
  iam.check_scope_write_access(&scope).await?;

  let publishing_tasks = db
    .list_publishing_tasks_for_package(&scope, &package)
    .await?;

  Ok(
    publishing_tasks
      .into_iter()
      .map(|task| task.into())
      .collect(),
  )
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/score",
  skip(req),
  fields(scope, package)
)]
pub async fn get_score_handler(
  req: Request<Body>,
) -> ApiResult<ApiPackageScore> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;
  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let db = req.data::<Database>().unwrap();
  let (pkg, _, meta) = db
    .get_package(&scope, &package)
    .await?
    .ok_or(ApiError::PackageNotFound)?;

  check_private_read_access(&req, &scope, &package, pkg.is_private).await?;

  Ok(ApiPackageScore::from((&meta, &pkg)))
}

#[instrument(
  name = "GET /api/scopes/:scope/packages/:package/check-access",
  skip(req),
  err,
  fields(scope, package)
)]
pub async fn check_access_handler(
  req: Request<Body>,
) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  let package = req.param_package()?;

  Span::current().record("scope", field::display(&scope));
  Span::current().record("package", field::display(&package));

  let db = req.data::<Database>().unwrap();
  check_read_access(&req, db, &scope, &package).await?;

  Ok(
    Response::builder()
      .status(StatusCode::NO_CONTENT)
      .body(Body::empty())
      .unwrap(),
  )
}

fn check_read_access<'a>(
  req: &'a Request<Body>,
  db: &'a Database,
  scope: &'a ScopeName,
  package: &'a PackageName,
) -> impl std::future::Future<Output = Result<bool, ApiError>> + Send + 'a {
  let iam = req.iam();
  let opt_out = util::shared_cache_opt_out(req);
  async move {
    let is_private = db
      .get_package_is_private(scope, package)
      .await?
      .ok_or(ApiError::PackageNotFound)?;
    if is_private {
      opt_out();
      if !iam.can_read_private_package(scope, package).await {
        return Err(ApiError::PackageNotFound);
      }
    }
    Ok(is_private)
  }
}

fn check_private_read_access<'a>(
  req: &'a Request<Body>,
  scope: &'a ScopeName,
  package: &'a PackageName,
  is_private: bool,
) -> impl std::future::Future<Output = Result<(), ApiError>> + Send + 'a {
  let iam = req.iam();
  if is_private {
    util::shared_cache_opt_out(req)();
  }
  async move {
    if is_private && !iam.can_read_private_package(scope, package).await {
      return Err(ApiError::PackageNotFound);
    }
    Ok(())
  }
}

#[cfg(test)]
mod test {
  use crate::api::ApiDependencyGraphItem;
  use crate::api::ApiDependencyKind;
  use crate::api::ApiDependent;
  use crate::api::ApiList;
  use crate::api::ApiMetrics;
  use crate::api::ApiPackage;
  use crate::api::ApiPackageScore;
  use crate::api::ApiPackageVersion;
  use crate::api::ApiPackageVersionDocs;
  use crate::api::ApiPackageVersionSource;
  use crate::api::ApiPublishingTask;
  use crate::api::ApiSource;
  use crate::api::ApiSourceDirEntry;
  use crate::api::ApiSourceDirEntryKind;
  use crate::api::{ApiDependency, ApiReadmeSource};
  use crate::token::create_token;
  use crate::util::test::ApiResultExt;
  use crate::util::test::FakeFallbackRegistry;
  use crate::util::test::TestSetup;
  use crate::util::test::process_tarball_setup;
  use crate::util::test::process_tarball_setup2;
  use axum::body::Body;
  use chrono::Utc;
  use hyper::StatusCode;
  use indexmap::IndexSet;
  use serde_json::json;
  use shared::MAX_PUBLISH_TARBALL_SIZE;
  use shared::db::CreatePackageResult;
  use shared::db::CreatePublishingTaskResult;
  use shared::ids::{
    PackageName, PackagePath, ScopeDescription, ScopeName, Version,
  };
  use shared::models::DownloadKind;
  use shared::models::ExportsMap;
  use shared::models::NewGithubRepository;
  use shared::models::NewPackageVersion;
  use shared::models::NewPublishingTask;
  use shared::models::NewScopeInvite;
  use shared::models::NewScopeMember;
  use shared::models::PackagePublishPermission;
  use shared::models::Permission;
  use shared::models::Permissions;
  use shared::models::PublishingTaskStatus;
  use shared::models::TokenType;
  use shared::models::VersionDownloadCount;
  use shared::s3::S3UploadOptions;
  use shared::s3::UploadTaskBody;
  use shared::test::create_mock_tarball;

  #[tokio::test]
  async fn test_packages_list() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    for i in 1..=150 {
      let name = PackageName::new(format!("foo{i}")).unwrap();
      let res = t
        .ephemeral_database
        .create_package(&scope, &name)
        .await
        .unwrap();

      t.ephemeral_database
        .update_package_github_repository(
          &t.user1.user.id,
          false,
          &scope,
          &name,
          NewGithubRepository {
            id: i % 10,
            owner: "foo",
            name: "bar",
          },
        )
        .await
        .unwrap();
      assert!(matches!(res, CreatePackageResult::Ok(_)));
    }

    let mut resp = t.http().get("/api/packages").call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 100);

    let mut resp = t.http().get("/api/packages?page=0").call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 100);

    let mut resp = t.http().get("/api/packages?page=2").call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 50);

    let mut resp = t.http().get("/api/packages?page=3").call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 0);

    let mut resp = t.http().get("/api/packages?limit=1").call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 1);

    let mut resp = t.http().get("/api/packages?limit=53").call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 53);

    let mut resp = t
      .http()
      .get("/api/packages?limit=400")
      .call()
      .await
      .unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 100);

    let mut resp = t
      .http()
      .get("/api/packages?page=2&limit=23")
      .call()
      .await
      .unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 23);

    let mut resp = t
      .http()
      .get("/api/packages?query=bar")
      .call()
      .await
      .unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 0);

    let mut resp = t
      .http()
      .get("/api/packages?query=foo12")
      .call()
      .await
      .unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 11);

    let mut resp = t
      .http()
      .get(format!("/api/packages?query={}%20foo12", scope))
      .call()
      .await
      .unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 100);

    let url = format!("/api/packages?query=@{}&limit=10", t.scope.scope);
    // Check that search starting with `@` also works
    let mut resp = t.http().get(url).call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 10);

    let url = format!("/api/packages?query=@{}/foo&limit=15", t.scope.scope);
    // Check that search with `@scope/package` also works
    let mut resp = t.http().get(url).call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 15);

    let url = format!("/api/packages?gitHubRepoId={}", 5);
    // Check that search with `@scope/package` also works
    let mut resp = t.http().get(url).call().await.unwrap();
    let packages: ApiList<ApiPackage> = resp.expect_ok().await;
    assert_eq!(packages.items.len(), 15);
  }

  #[tokio::test]
  async fn test_packages_create() {
    let mut t = TestSetup::new().await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages")
      .body_json(json!({
        "package": "foo"
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.name, PackageName::try_from("foo").unwrap());

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages")
      .body_json(json!({
        "package": "foo"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::CONFLICT, "packageAlreadyExists")
      .await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages")
      .body_json(json!({
        "package": "f-oo"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::CONFLICT, "packageAlreadyExists")
      .await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope2/packages")
      .body_json(json!({
        "package": "foo"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeMember")
      .await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages")
      .body_json(json!({
        "package": "somebadword"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "packageNameNotAllowed")
      .await;

    // create scope2 for user2, try creating a package with user1
    let scope2 = ScopeName::new("scope2".into()).unwrap();
    t.db()
      .create_scope(
        &t.user2.user.id,
        false,
        &scope2,
        t.user2.user.id,
        &ScopeDescription::default(),
      )
      .await
      .unwrap();
    let mut resp = t
      .http()
      .post("/api/scopes/scope2/packages")
      .body_json(json!({
        "package": "foo"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeMember")
      .await;
  }

  #[tokio::test]
  async fn test_packages_get() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.name, name);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo2")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    let mut resp = t
      .http()
      .get("/api/scopes/scope2/packages/foo")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    let mut resp = t
      .http()
      .get("/api/scopes/scope__asd/packages/foo")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "malformedRequest")
      .await;
  }

  #[tokio::test]
  async fn test_package_versions_list() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions")
      .call()
      .await
      .unwrap();
    let list: ApiList<ApiPackageVersion> = resp.expect_ok().await;
    assert!(list.items.is_empty());
    assert_eq!(list.total, 0);

    t.ephemeral_database
      .create_package_version_for_test(NewPackageVersion {
        scope: &scope,
        name: &name,
        version: &"1.0.0".try_into().unwrap(),
        user_id: None,
        readme_path: None,
        uses_npm: false,
        exports: &ExportsMap::mock(),
        meta: Default::default(),
        license: "MIT".to_string(),
      })
      .await
      .unwrap();

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions")
      .call()
      .await
      .unwrap();
    let list: ApiList<ApiPackageVersion> = resp.expect_ok().await;
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.total, 1);
    assert_eq!(list.items[0].version.to_string(), "1.0.0");

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo2/versions")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;
  }

  #[tokio::test]
  async fn test_package_version() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageVersionNotFound")
      .await;

    let version = Version::new("1.2.3").unwrap();
    let res = t
      .ephemeral_database
      .create_package_version_for_test(NewPackageVersion {
        scope: &scope,
        name: &name,
        version: &version,
        user_id: None,
        readme_path: None,
        uses_npm: false,
        exports: &ExportsMap::mock(),
        meta: Default::default(),
        license: "MIT".to_string(),
      })
      .await
      .unwrap();

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3")
      .call()
      .await
      .unwrap();
    let version: ApiPackageVersion = resp.expect_ok().await;
    assert_eq!(version.version, res.version);
    assert_eq!(version.uses_npm, res.uses_npm);
  }

  #[tokio::test]
  async fn test_package_provenance() {
    use crate::provenance::*;
    use base64::Engine;
    use base64::prelude::BASE64_STANDARD;
    use sha2::Digest;

    let mut t = TestSetup::new().await;
    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    t.ephemeral_database
      .create_package_version_for_test(NewPackageVersion {
        scope: &scope,
        name: &name,
        version: &"1.0.0".try_into().unwrap(),
        user_id: None,
        readme_path: None,
        uses_npm: false,
        exports: &ExportsMap::mock(),
        meta: Default::default(),
        license: "MIT".to_string(),
      })
      .await
      .unwrap();

    // Store a version manifest for 1.0.0 so the provenance endpoint has
    // something to bind the attestation to. The digest the client attests is the
    // SHA-256 of these exact bytes (jsr-io/jsr#1474). 1.0.1 deliberately has no
    // manifest, which exercises the fail-closed path below.
    let manifest =
      br#"{"exports":{".":"/mod.ts"},"manifest":{},"moduleGraph2":{}}"#;
    let manifest_digest = format!("{:x}", sha2::Sha256::digest(manifest));
    t.buckets()
      .modules_bucket
      .upload(
        shared::s3_paths::version_metadata(
          &scope,
          &name,
          &"1.0.0".try_into().unwrap(),
        )
        .into(),
        UploadTaskBody::Bytes(manifest.as_slice().into()),
        S3UploadOptions {
          content_type: Some("application/json".into()),
          cache_control: None,
          gzip_encoded: false,
        },
      )
      .await
      .unwrap();

    fn update_bundle_subject(bundle: &mut ProvenanceBundle, subject: Subject) {
      let subject = serde_json::json!({ "subject": [subject] });
      bundle.content.dsse_envelope.payload = BASE64_STANDARD
        .encode(serde_json::to_string(&subject).unwrap().as_bytes());
    }

    let mut bundle = ProvenanceBundle {
      media_type: "application/vnd.dsse.envelope.v1+json".to_string(),
      content: SignatureBundle {
        case: "dsseEnvelope".to_string(),
        dsse_envelope: Envelope {
          payload_type: "application/vnd.dsse.payload.v1+json".to_string(),
          payload: String::new(),
          signatures: [Signature {
            keyid: "keyid".to_string(),
            sig: "sig".to_string(),
          }],
        },
      },
      verification_material: VerificationMaterial {
        content: VerificationMaterialContent {
          case: "x509CertificateChain".to_string(),
          x509_certificate_chain: X509CertificateChain {
            certificates: [X509Certificate {
              raw_bytes: r#"-----BEGIN CERTIFICATE-----
MIIG2zCCBmGgAwIBAgIUdUUoLhVrbR1wlbMHQMvIvVNdv2swCgYIKoZIzj0EAwMw
NzEVMBMGA1UEChMMc2lnc3RvcmUuZGV2MR4wHAYDVQQDExVzaWdzdG9yZS1pbnRl
cm1lZGlhdGUwHhcNMjQwMjIzMTIxNjEyWhcNMjQwMjIzMTIyNjEyWjAAMFkwEwYH
KoZIzj0CAQYIKoZIzj0DAQcDQgAE3fcivk8ZWrFj83WJkVyWDQnpoTqQufcdFhVC
fbLmZ0Og/a5hIpDRM6QOsXeYb/esLET04MUJ9uov7T9IlkNqoaOCBYAwggV8MA4G
A1UdDwEB/wQEAwIHgDATBgNVHSUEDDAKBggrBgEFBQcDAzAdBgNVHQ4EFgQUrTqv
YqpMAh8yT1xr/zT5/0LVdEQwHwYDVR0jBBgwFoAU39Ppz1YkEZb5qNjpKFWixi4Y
ZD8waQYDVR0RAQH/BF8wXYZbaHR0cHM6Ly9naXRodWIuY29tL2xpdHRsZWRpdnkv
dGVzdF9wcm92ZW5hbmNlLy5naXRodWIvd29ya2Zsb3dzL3B1Ymxpc2gueW1sQHJl
ZnMvaGVhZHMvbWFpbjA5BgorBgEEAYO/MAEBBCtodHRwczovL3Rva2VuLmFjdGlv
bnMuZ2l0aHVidXNlcmNvbnRlbnQuY29tMBIGCisGAQQBg78wAQIEBHB1c2gwNgYK
KwYBBAGDvzABAwQoOTA2ZTQxNzljNzAxOTZiODE3OGNkZmYxMTdiZDMxYmUyOWJi
YjViZjAVBgorBgEEAYO/MAEEBAdQdWJsaXNoMCgGCisGAQQBg78wAQUEGmxpdHRs
ZWRpdnkvdGVzdF9wcm92ZW5hbmNlMB0GCisGAQQBg78wAQYED3JlZnMvaGVhZHMv
bWFpbjA7BgorBgEEAYO/MAEIBC0MK2h0dHBzOi8vdG9rZW4uYWN0aW9ucy5naXRo
dWJ1c2VyY29udGVudC5jb20wawYKKwYBBAGDvzABCQRdDFtodHRwczovL2dpdGh1
Yi5jb20vbGl0dGxlZGl2eS90ZXN0X3Byb3ZlbmFuY2UvLmdpdGh1Yi93b3JrZmxv
d3MvcHVibGlzaC55bWxAcmVmcy9oZWFkcy9tYWluMDgGCisGAQQBg78wAQoEKgwo
OTA2ZTQxNzljNzAxOTZiODE3OGNkZmYxMTdiZDMxYmUyOWJiYjViZjAdBgorBgEE
AYO/MAELBA8MDWdpdGh1Yi1ob3N0ZWQwPQYKKwYBBAGDvzABDAQvDC1odHRwczov
L2dpdGh1Yi5jb20vbGl0dGxlZGl2eS90ZXN0X3Byb3ZlbmFuY2UwOAYKKwYBBAGD
vzABDQQqDCg5MDZlNDE3OWM3MDE5NmI4MTc4Y2RmZjExN2JkMzFiZTI5YmJiNWJm
MB8GCisGAQQBg78wAQ4EEQwPcmVmcy9oZWFkcy9tYWluMBkGCisGAQQBg78wAQ8E
CwwJNzYyMjEzNzMxMC0GCisGAQQBg78wARAEHwwdaHR0cHM6Ly9naXRodWIuY29t
L2xpdHRsZWRpdnkwGAYKKwYBBAGDvzABEQQKDAgzNDk5NzY2NzBrBgorBgEEAYO/
MAESBF0MW2h0dHBzOi8vZ2l0aHViLmNvbS9saXR0bGVkaXZ5L3Rlc3RfcHJvdmVu
YW5jZS8uZ2l0aHViL3dvcmtmbG93cy9wdWJsaXNoLnltbEByZWZzL2hlYWRzL21h
aW4wOAYKKwYBBAGDvzABEwQqDCg5MDZlNDE3OWM3MDE5NmI4MTc4Y2RmZjExN2Jk
MzFiZTI5YmJiNWJmMBQGCisGAQQBg78wARQEBgwEcHVzaDBgBgorBgEEAYO/MAEV
BFIMUGh0dHBzOi8vZ2l0aHViLmNvbS9saXR0bGVkaXZ5L3Rlc3RfcHJvdmVuYW5j
ZS9hY3Rpb25zL3J1bnMvODAxOTAzMzc5NC9hdHRlbXB0cy8xMBYGCisGAQQBg78w
ARYECAwGcHVibGljMIGKBgorBgEEAdZ5AgQCBHwEegB4AHYA3T0wasbHETJjGR4c
mWc3AqJKXrjePK3/h4pygC8p7o4AAAGN1eUDuwAABAMARzBFAiB6G5EBxgUPYaoW
SU1hUeEAZOnqokMY57t4jIrt7zJ80gIhAP7z1Zvk6VSnYFN1WR5qXfuoKap9dRhk
kAguMO4NhRiAMAoGCCqGSM49BAMDA2gAMGUCMDwUicp4AAidIGwe4Ni8ySKAAm2u
rEeAxlF/0gbORF8pwLz5xbFlwYgy+fkN1pPZBgIxAItCHii6tGPOZOJlsjiR+dGr
ggHohNAjhbzDaY2iBW/m3NC5dehGUP4T2GBo/cwGhg==
-----END CERTIFICATE-----"#
                .to_string(),
            }],
          },
        },
        tlog_entries: [TlogEntry {
          log_index: 73446963,
        }],
      },
    };

    // Security regression test (gist forgery): the certificate above is a real
    // GitHub Actions Fulcio certificate, so it chains to Fulcio and has a valid
    // GitHub Actions identity — but the DSSE envelope is signed with a bogus
    // signature ("sig") that the attacker fabricated. This used to be accepted
    // (provenance verification skipped the DSSE signature entirely); it must now
    // be rejected, and the package must not gain a provenance badge.
    update_bundle_subject(
      &mut bundle,
      Subject {
        name: format!("pkg:jsr/@{}/{}@1.0.0", scope, name),
        digest: SubjectDigest {
          sha256: manifest_digest,
        },
      },
    );
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.0.0/provenance")
      .body_json(serde_json::json!({ "bundle": bundle }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "invalidProvenanceBundle")
      .await;

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/score")
      .call()
      .await
      .unwrap();
    let score: ApiPackageScore = resp.expect_ok().await;
    assert!(!score.has_provenance);

    // Invalid subject.
    update_bundle_subject(
      &mut bundle,
      Subject {
        name: format!("pkg:jsr/@someotherscope/{}@1.0.0", name),
        digest: SubjectDigest {
          sha256: "baz".to_string(),
        },
      },
    );
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.0.0/provenance")
      .body_json(serde_json::json!({ "bundle": bundle }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "invalidProvenanceBundle")
      .await;

    // Invalid certificate.
    bundle
      .verification_material
      .content
      .x509_certificate_chain
      .certificates[0]
      .raw_bytes = "invalid".to_string();
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.0.0/provenance")
      .body_json(serde_json::json!({ "bundle": bundle }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "invalidProvenanceBundle")
      .await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.0.1/provenance")
      .body_json(serde_json::json!({ "bundle": bundle }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::INTERNAL_SERVER_ERROR, "internalServerError")
      .await;
  }

  #[tokio::test]
  async fn test_package_latest_version() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    t.ephemeral_database
      .create_package_version_for_test(NewPackageVersion {
        scope: &scope,
        name: &name,
        version: &"1.0.0".try_into().unwrap(),
        user_id: None,
        readme_path: None,
        uses_npm: false,
        exports: &ExportsMap::mock(),
        meta: Default::default(),
        license: "MIT".to_string(),
      })
      .await
      .unwrap();

    t.ephemeral_database
      .create_package_version_for_test(NewPackageVersion {
        scope: &scope,
        name: &name,
        version: &"1.0.1".try_into().unwrap(),
        user_id: None,
        readme_path: None,
        uses_npm: false,
        exports: &ExportsMap::mock(),
        meta: Default::default(),
        license: "MIT".to_string(),
      })
      .await
      .unwrap();

    t.ephemeral_database
      .create_package_version_for_test(NewPackageVersion {
        scope: &scope,
        name: &name,
        version: &"1.0.2-prerelease".try_into().unwrap(),
        user_id: None,
        readme_path: None,
        uses_npm: false,
        exports: &ExportsMap::mock(),
        meta: Default::default(),
        license: "MIT".to_string(),
      })
      .await
      .unwrap();

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.latest_version.unwrap(), "1.0.1");
  }

  #[tokio::test]
  async fn update_package_description() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.description, "");

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "description": "  foo \n  "
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.description, "foo");

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "description": "foo\nbar"
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.description, "foo bar");

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "description": "foo".repeat(100)
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "malformedRequest")
      .await;

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "description": "foo\0baz"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "malformedRequest")
      .await;

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.description, "foo bar");

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo2")
      .body_json(json!({
        "description": "bar"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;
  }

  #[tokio::test]
  async fn package_manifests_include_github_repository() {
    let mut t = TestSetup::new().await;

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(
      task.status,
      PublishingTaskStatus::Success,
      "{:?}",
      task.error
    );

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();

    let download_meta_json = |t: &TestSetup| {
      let bucket = t.buckets.modules_bucket.clone();
      async move {
        let json = bucket
          .download("@scope/foo/meta.json".into())
          .await
          .unwrap()
          .unwrap();
        serde_json::from_slice::<serde_json::Value>(&json).unwrap()
      }
    };
    let download_npm_manifest = |t: &TestSetup| {
      let bucket = t.buckets.npm_bucket.clone();
      async move {
        let json = bucket
          .download("@jsr/scope__foo".into())
          .await
          .unwrap()
          .unwrap();
        serde_json::from_slice::<serde_json::Value>(&json).unwrap()
      }
    };

    // No repository is linked yet, so the manifests don't contain one.
    let meta_json = download_meta_json(&t).await;
    assert!(meta_json.get("githubRepository").is_none());
    let npm_json = download_npm_manifest(&t).await;
    assert!(npm_json.get("repository").is_none());

    t.ephemeral_database
      .update_package_github_repository(
        &t.user1.user.id,
        false,
        &scope,
        &name,
        NewGithubRepository {
          id: 42,
          owner: "octocat",
          name: "hello-world",
        },
      )
      .await
      .unwrap();

    // Yank state updates regenerate the manifests, which now include the
    // linked repository.
    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo/versions/1.2.3")
      .body_json(json!({ "yanked": false }))
      .call()
      .await
      .unwrap();
    resp.expect_ok_no_content().await;

    let meta_json = download_meta_json(&t).await;
    assert_eq!(
      meta_json.get("githubRepository").unwrap(),
      &json!({ "owner": "octocat", "name": "hello-world" })
    );
    let npm_json = download_npm_manifest(&t).await;
    let expected_repository = json!({
      "type": "git",
      "url": "git+https://github.com/octocat/hello-world.git"
    });
    assert_eq!(npm_json.get("repository").unwrap(), &expected_repository);
    assert_eq!(
      npm_json["versions"]["1.2.3"].get("repository").unwrap(),
      &expected_repository
    );

    // Unlinking the repository regenerates the manifests without it.
    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({ "githubRepository": null }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.github_repository.is_none());

    let meta_json = download_meta_json(&t).await;
    assert!(meta_json.get("githubRepository").is_none());
    let npm_json = download_npm_manifest(&t).await;
    assert!(npm_json.get("repository").is_none());
    assert!(npm_json["versions"]["1.2.3"].get("repository").is_none());
  }

  #[tokio::test]
  async fn update_package_runtime_compat() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.runtime_compat.browser, None);
    assert_eq!(package.runtime_compat.deno, None);
    assert_eq!(package.runtime_compat.node, None);
    assert_eq!(package.runtime_compat.workerd, None);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "runtimeCompat": {
          "deno": true
        }
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.runtime_compat.browser, None);
    assert_eq!(package.runtime_compat.deno, Some(true));
    assert_eq!(package.runtime_compat.node, None);
    assert_eq!(package.runtime_compat.workerd, None);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "runtimeCompat": {
          "browser": true,
          "node": false
        }
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.runtime_compat.browser, Some(true));
    assert_eq!(package.runtime_compat.deno, None);
    assert_eq!(package.runtime_compat.node, Some(false));
    assert_eq!(package.runtime_compat.workerd, None);
    assert_eq!(package.runtime_compat.bun, None);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.runtime_compat.browser, Some(true));
    assert_eq!(package.runtime_compat.deno, None);
    assert_eq!(package.runtime_compat.node, Some(false));
    assert_eq!(package.runtime_compat.workerd, None);
    assert_eq!(package.runtime_compat.bun, None);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo2")
      .body_json(json!({
        "runtimeCompat": {
          "browser": true,
          "node": false
        }
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;
  }

  #[tokio::test]
  async fn update_package_is_featured() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.when_featured.is_none());

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "isFeatured": true
      }))
      .call()
      .await
      .unwrap();
    // Non-staff users can make package featured.
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotAuthorized")
      .await;

    let staff_token = t.staff_user.token.to_string();

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "isFeatured": true
      }))
      .token(Some(&staff_token))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.when_featured.is_some());

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "isFeatured": false
      }))
      .token(Some(&staff_token))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.when_featured.is_none());
  }

  #[tokio::test]
  async fn update_package_readme_source() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.readme_source, ApiReadmeSource::JSDoc);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "readmeSource": "readme"
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.readme_source, ApiReadmeSource::Readme);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "readmeSource": "jsdoc"
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert_eq!(package.readme_source, ApiReadmeSource::JSDoc);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo2")
      .body_json(json!({
        "readmeSource": "readme"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;
  }

  #[tokio::test]
  async fn test_package_limit() {
    let t = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    t.ephemeral_database
      .update_scope_limits(
        &t.staff_user.user.id,
        &t.scope.scope,
        Some(10),
        Some(100),
        Some(100),
      )
      .await
      .unwrap();

    for i in 1..=11 {
      let name = PackageName::new(format!("foo{i}")).unwrap();
      let res = t.ephemeral_database.create_package(&scope, &name).await;

      if i < 11 {
        assert!(matches!(res.unwrap(), CreatePackageResult::Ok(_)));
      } else {
        assert!(matches!(
          res.unwrap(),
          CreatePackageResult::PackageLimitExceeded(10)
        ));
      }
    }
  }

  #[tokio::test]
  async fn test_package_weekly_limit() {
    let t = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    t.ephemeral_database
      .update_scope_limits(
        &t.staff_user.user.id,
        &t.scope.scope,
        Some(100),
        Some(10),
        Some(100),
      )
      .await
      .unwrap();

    for i in 1..=11 {
      let name = PackageName::new(format!("foo{i}")).unwrap();
      let res = t.ephemeral_database.create_package(&scope, &name).await;

      if i < 11 {
        assert!(matches!(res.unwrap(), CreatePackageResult::Ok(_)));
      } else {
        assert!(matches!(
          res.unwrap(),
          CreatePackageResult::WeeklyPackageLimitExceeded(10)
        ));
      }
    }
  }

  #[tokio::test]
  async fn test_publishing_attempts_weekly_limit() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    t.ephemeral_database
      .update_scope_limits(
        &t.staff_user.user.id,
        &t.scope.scope,
        Some(100),
        Some(100),
        Some(10),
      )
      .await
      .unwrap();

    let name = PackageName::new("foo".to_owned()).unwrap();
    let config_file = PackagePath::try_from("/jsr.json").unwrap();

    let CreatePackageResult::Ok(package) =
      t.db().create_package(&scope, &name).await.unwrap()
    else {
      unreachable!();
    };

    for i in 1..=10 {
      let res = t
        .db()
        .create_publishing_task(NewPublishingTask {
          package_scope: &scope,
          package_name: &package.name,
          package_version: &Version::new(&format!("0.0.{i}")).unwrap(),
          config_file: &config_file,
          user_id: None,
        })
        .await
        .unwrap();
      assert!(
        matches!(res, CreatePublishingTaskResult::Created(_)),
        "{res:?}",
      );
    }

    let data = create_mock_tarball("ok");
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .body(Body::from(data))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(
        StatusCode::BAD_REQUEST,
        "weeklyPublishAttemptsLimitExceeded",
      )
      .await;
  }

  #[tokio::test]
  async fn test_publishing_with_missing_auth() {
    let mut t = TestSetup::new().await;

    let permission =
      Permission::PackagePublish(PackagePublishPermission::Scope {
        scope: ScopeName::new("otherscope".to_owned()).unwrap(),
      });

    let token = create_token(
      &t.db(),
      t.user1.user.id,
      TokenType::Web,
      None,
      None,
      Some(Permissions(vec![permission])),
    )
    .await
    .unwrap();

    let scope = t.scope.scope.clone();

    let name = PackageName::new("foo".to_owned()).unwrap();

    let CreatePackageResult::Ok(_) =
      t.db().create_package(&scope, &name).await.unwrap()
    else {
      unreachable!();
    };

    let data = create_mock_tarball("ok");
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .token(Some(&token))
      .body(Body::from(data))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "missingPermission")
      .await;
  }

  #[tokio::test]
  async fn test_package_docs() {
    let mut t = TestSetup::new().await;

    // unpublished package
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/0.0.1/docs")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // index page (pinned version): usage snippets install exactly this
    // version, and the jsr specifier is pinned to it
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/docs")
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content {
        version,
        comrak_css: _,
        script: _,
        breadcrumbs,
        toc,
        main: _,
      } => {
        assert_eq!(version.version, task.package_version);
        assert!(breadcrumbs.is_none(), "{:?}", breadcrumbs);
        let toc_json = serde_json::to_string(&toc).unwrap();
        assert!(
          toc_json.contains("deno add jsr:@scope/foo@1.2.3"),
          "{toc_json}"
        );
        assert!(toc_json.contains("jsr:@scope/foo@1.2.3"), "{toc_json}");
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }

    // index page (latest): add commands are unversioned, but the direct jsr
    // specifier carries a caret constraint on the latest version
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/latest/docs")
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content { toc, .. } => {
        let toc_json = serde_json::to_string(&toc).unwrap();
        assert!(
          !toc_json.contains("deno add jsr:@scope/foo@1.2.3"),
          "{toc_json}"
        );
        assert!(toc_json.contains("jsr:@scope/foo@^1.2.3"), "{toc_json}");
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }

    // all_symbols page
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/docs?all_symbols")
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content {
        version,
        comrak_css: _,
        script: _,
        breadcrumbs,
        toc: _,
        main: _,
      } => {
        assert_eq!(version.version, task.package_version);
        assert!(breadcrumbs.is_some());
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }

    // symbol page
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/docs?symbol=hello")
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content {
        version,
        comrak_css: _,
        script: _,
        breadcrumbs,
        toc: _,
        main: _,
      } => {
        assert_eq!(version.version, task.package_version);
        assert!(breadcrumbs.is_some());
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }

    // symbol page
    let mut resp = t
      .http()
      .get(format!(
        "/api/scopes/scope/packages/foo/versions/1.2.3/docs?symbol={}",
        urlencoding::encode("读取多键1")
      ))
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content {
        version,
        comrak_css: _,
        script: _,
        breadcrumbs,
        toc: _,
        main: _,
      } => {
        assert_eq!(version.version, task.package_version);
        assert!(breadcrumbs.is_some());
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }

    // search
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/docs/search")
      .call()
      .await
      .unwrap();
    let search: serde_json::Value = resp.expect_ok().await;
    assert_eq!(
      search,
      json!({"kind":"search","nodes":[{"id":"namespace_hello","kind":[{"kind":"Variable","char":"v","title":"Variable"}],"name":"hello","file":".","doc":"This is a test constant.","url":"/@scope/foo@1.2.3/doc/~/hello","deprecated":false},{"id":"namespace_读取多键1","kind":[{"kind":"Variable","char":"v","title":"Variable"}],"name":"读取多键1","file":".","doc":"","url":"/@scope/foo@1.2.3/doc/~/读取多键1","deprecated":false}]}),
    );

    // symbol doesn't exist
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/docs?symbol=asdf")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "entrypointOrSymbolNotFound")
      .await;

    // entrypoint doesn't exist
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/docs?entrypoint=asdf")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "entrypointOrSymbolNotFound")
      .await;

    // the "latest" alias resolves to the latest version
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/latest/docs")
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content { version, .. } => {
        assert_eq!(version.version, task.package_version);
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }

    // docs are only served for the latest version; any other version is
    // rejected so callers fall back to the latest version
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.0.0/docs")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "docsOnlyForLatestVersion")
      .await;
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.0.0/docs/search")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "docsOnlyForLatestVersion")
      .await;
    let mut resp = t
      .http()
      .get(
        "/api/scopes/scope/packages/foo/versions/1.0.0/docs/search_structured",
      )
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "docsOnlyForLatestVersion")
      .await;

    // the diff view is disabled
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/diff/1.0.0/1.2.3?all_symbols")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "diffDisabled")
      .await;
  }

  #[tokio::test]
  async fn test_package_docs_merged_export_name() {
    let mut t = TestSetup::new().await;

    let task =
      process_tarball_setup(&t, create_mock_tarball("merged_export_name"))
        .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // `ArrayExpression` is both a re-exported function (through a value
    // `export *`) and an interface (through an `export type *`); the symbol
    // page must show both.
    let mut resp = t
      .http()
      .get(
        "/api/scopes/scope/packages/foo/versions/1.2.3/docs?symbol=ArrayExpression",
      )
      .call()
      .await
      .unwrap();
    let docs: ApiPackageVersionDocs = resp.expect_ok().await;
    match docs {
      ApiPackageVersionDocs::Content { main, .. } => {
        let main = serde_json::to_string(&main).unwrap();
        assert!(
          main.contains("builder function"),
          "function part missing from symbol page: {main}"
        );
        assert!(
          main.contains("node interface"),
          "interface part missing from symbol page: {main}"
        );
      }
      ApiPackageVersionDocs::Redirect { .. } => panic!(),
    }
  }

  #[tokio::test]
  async fn test_package_docs_prerelease_only() {
    let mut t = TestSetup::new().await;

    // publish a package that only has a prerelease version (no stable release)
    let package_name = PackageName::try_from("foo").unwrap();
    let version = Version::try_from("1.2.3-alpha.1").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("ok_prerelease"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // with no stable release, docs fall back to the latest prerelease for both
    // the "latest" alias and the explicit prerelease version
    for path in [
      "/api/scopes/scope/packages/foo/versions/latest/docs",
      "/api/scopes/scope/packages/foo/versions/1.2.3-alpha.1/docs",
    ] {
      let mut resp = t.http().get(path).call().await.unwrap();
      let docs: ApiPackageVersionDocs = resp.expect_ok().await;
      match docs {
        ApiPackageVersionDocs::Content { version, .. } => {
          assert_eq!(version.version, task.package_version);
        }
        ApiPackageVersionDocs::Redirect { .. } => panic!(),
      }
    }

    // a version that is not the latest prerelease is still rejected
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.0.0/docs")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "docsOnlyForLatestVersion")
      .await;
  }

  #[tokio::test]
  async fn test_package_dependencies_and_dependents() {
    let mut t = TestSetup::new().await;

    // unpublished package
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/0.0.1/dependencies")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // Empty deps
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/dependencies")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependency> = resp.expect_ok().await;
    assert_eq!(deps.len(), 0);
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(dependents.items.len(), 0);

    // Now publish a package that has a few deps

    let package_name = PackageName::try_from("bar").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/bar/versions/1.2.3/dependencies")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependency> = resp.expect_ok().await;
    assert_eq!(
      deps,
      vec![
        ApiDependency {
          kind: ApiDependencyKind::Jsr,
          name: "@scope/foo".to_string(),
          constraint: "1".to_string(),
          path: "".to_string(),
          fallback_url: None,
        },
        ApiDependency {
          kind: ApiDependencyKind::Npm,
          name: "express".to_string(),
          constraint: "4".to_string(),
          path: "".to_string(),
          fallback_url: None,
        },
      ],
    );

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(
      &dependents.items,
      &[ApiDependent {
        scope: "scope".try_into().unwrap(),
        package: "bar".try_into().unwrap(),
        versions: vec!["1.2.3".try_into().unwrap()],
        total_versions: 1,
      }]
    );

    let package_name = PackageName::try_from("bar").unwrap();
    let version = Version::try_from("1.2.4").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok2"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let package_name = PackageName::try_from("baz").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok3"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(
      &dependents.items,
      &[
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "bar".try_into().unwrap(),
          versions: vec![
            "1.2.3".try_into().unwrap(),
            "1.2.4".try_into().unwrap()
          ],
          total_versions: 2,
        },
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "baz".try_into().unwrap(),
          versions: vec!["1.2.3".try_into().unwrap()],
          total_versions: 1,
        }
      ]
    );
    assert_eq!(dependents.total, 2);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents?limit=1")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(
      dependents.items,
      vec![ApiDependent {
        scope: "scope".try_into().unwrap(),
        package: "bar".try_into().unwrap(),
        versions: vec![
          "1.2.3".try_into().unwrap(),
          "1.2.4".try_into().unwrap()
        ],
        total_versions: 2,
      }]
    );
    assert_eq!(dependents.total, 2);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents?limit=1&page=2")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(
      dependents.items,
      vec![ApiDependent {
        scope: "scope".try_into().unwrap(),
        package: "baz".try_into().unwrap(),
        versions: vec!["1.2.3".try_into().unwrap()],
        total_versions: 1,
      }]
    );
    assert_eq!(dependents.total, 2);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents?versions_per_package_limit=1")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(
      dependents.items,
      vec![
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "bar".try_into().unwrap(),
          versions: vec!["1.2.3".try_into().unwrap(),],
          total_versions: 2,
        },
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "baz".try_into().unwrap(),
          versions: vec!["1.2.3".try_into().unwrap()],
          total_versions: 1,
        },
      ],
    );
    assert_eq!(dependents.total, 2);

    // Packages that depend on this package through the npm compatibility
    // layer (`npm:@jsr/scope__name`) are also counted as dependents.
    let package_name = PackageName::try_from("qux").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok_npm_mapped"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/qux/versions/1.2.3/dependencies")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependency> = resp.expect_ok().await;
    assert_eq!(
      deps,
      vec![ApiDependency {
        kind: ApiDependencyKind::Npm,
        name: "@jsr/scope__foo".to_string(),
        constraint: "1".to_string(),
        path: "".to_string(),
        fallback_url: None,
      }],
    );

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/dependents")
      .call()
      .await
      .unwrap();
    let dependents: ApiList<ApiDependent> = resp.expect_ok().await;
    assert_eq!(
      dependents.items,
      vec![
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "bar".try_into().unwrap(),
          versions: vec![
            "1.2.3".try_into().unwrap(),
            "1.2.4".try_into().unwrap()
          ],
          total_versions: 2,
        },
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "baz".try_into().unwrap(),
          versions: vec!["1.2.3".try_into().unwrap()],
          total_versions: 1,
        },
        ApiDependent {
          scope: "scope".try_into().unwrap(),
          package: "qux".try_into().unwrap(),
          versions: vec!["1.2.3".try_into().unwrap()],
          total_versions: 1,
        },
      ],
    );
    assert_eq!(dependents.total, 3);
  }

  #[tokio::test]
  async fn test_package_dependencies_graph() {
    let mut t = TestSetup::new().await;

    // unpublished package
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/0.0.1/dependencies/graph")
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // Empty deps
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/versions/1.2.3/dependencies/graph")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependencyGraphItem> = resp.expect_ok().await;
    assert_eq!(
      deps,
      vec![ApiDependencyGraphItem {
        id: 0,
        dependency: super::DependencyKind::Root {
          path: "/mod.ts".to_string(),
        },
        children: IndexSet::new(),
        size: Some(155),
        media_type: Some("TypeScript".to_string()),
      }]
    );

    // Now publish a package that has a few deps
    let package_name = PackageName::try_from("bar").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/bar/versions/1.2.3/dependencies/graph")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependencyGraphItem> = resp.expect_ok().await;
    assert_eq!(
      deps,
      vec![
        ApiDependencyGraphItem {
          id: 1,
          dependency: super::DependencyKind::Jsr {
            scope: "scope".to_string(),
            package: "foo".to_string(),
            version: "1.2.3".to_string(),
            entrypoint: super::JsrEntrypoint::Entrypoint(".".to_string()),
            fallback_url: None,
          },
          children: IndexSet::new(),
          size: Some(155),
          media_type: Some("TypeScript".to_string())
        },
        ApiDependencyGraphItem {
          id: 0,
          dependency: super::DependencyKind::Root {
            path: "/mod.ts".to_string()
          },
          children: IndexSet::from([1]),
          size: Some(117),
          media_type: Some("TypeScript".to_string())
        }
      ]
    );

    // Both packages are above with their real sizes and media types, so the
    // graph is complete — but every module in it got there off the
    // `moduleGraph2` recorded when it was published, without its source ever
    // being fetched or parsed. Re-deriving all of that per request, by
    // downloading and parsing every module of every package in the graph, is
    // what made this endpoint slow.
    //
    // `bar`'s own modules are `file:` specifiers and `@scope/foo`'s are
    // registry URLs; the two take different routes to the same saving, so both
    // are asserted. Modules from the fallback registry are exempt — nothing
    // has published metadata for those.
    let parsed = super::MODULES_PARSED.lock().unwrap().clone();
    assert!(
      !parsed
        .iter()
        .any(|s| s.starts_with("file:") || s.contains("/@scope/foo/")),
      "modules were parsed instead of read from published metadata: {parsed:?}"
    );
  }

  #[tokio::test]
  async fn test_package_dependencies_graph_unknown_export() {
    let mut t = TestSetup::new().await;

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &PackageName::try_from("bar").unwrap(),
      &Version::try_from("1.2.3").unwrap(),
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let bucket = t.buckets.modules_bucket.clone();
    let mut meta: serde_json::Value = serde_json::from_slice(
      &bucket
        .download("@scope/foo/1.2.3_meta.json".into())
        .await
        .unwrap()
        .unwrap(),
    )
    .unwrap();
    meta["exports"] = json!({ "./other": "./mod.ts" });
    bucket
      .upload(
        "@scope/foo/1.2.3_meta.json".into(),
        UploadTaskBody::Bytes(serde_json::to_vec(&meta).unwrap().into()),
        S3UploadOptions {
          content_type: Some("application/json".into()),
          cache_control: None,
          gzip_encoded: false,
        },
      )
      .await
      .unwrap();

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/bar/versions/1.2.3/dependencies/graph")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependencyGraphItem> = resp.expect_ok().await;
    assert_eq!(deps.len(), 2, "{deps:?}");
    let error = deps
      .iter()
      .find(|dep| {
        matches!(
          &dep.dependency,
          super::DependencyKind::Error { error }
            if error.contains("Unknown export '.' for '@scope/foo@1.2.3'")
        )
      })
      .unwrap_or_else(|| panic!("no unknown export error node: {deps:?}"));
    let root = deps
      .iter()
      .find(|dep| matches!(dep.dependency, super::DependencyKind::Root { .. }))
      .unwrap();
    assert_eq!(root.children, IndexSet::from([error.id]));
  }

  #[tokio::test]
  async fn test_package_dependencies_graph_non_package_urls() {
    let mut t = TestSetup::new().await;

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &PackageName::try_from("bar").unwrap(),
      &Version::try_from("1.2.3").unwrap(),
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let bucket = t.buckets.modules_bucket.clone();
    let mut meta: serde_json::Value = serde_json::from_slice(
      &bucket
        .download("@scope/foo/1.2.3_meta.json".into())
        .await
        .unwrap()
        .unwrap(),
    )
    .unwrap();
    let range = json!([[0, 0], [0, 1]]);
    meta["moduleGraph2"]["/mod.ts"]["dependencies"] = json!([
      {
        "type": "static",
        "kind": "importType",
        "specifier": "../../../node_modules/undici/index.d.ts",
        "specifierRange": range,
      },
      {
        "type": "static",
        "kind": "import",
        "specifier": "../../../other/pkg/1.0.0/mod.ts",
        "specifierRange": range,
      },
      {
        "type": "static",
        "kind": "import",
        "specifier": "https://deno.land/std@0.200.0/path/mod.ts",
        "specifierRange": range,
      },
      {
        "type": "static",
        "kind": "import",
        "specifier": "../meta.json",
        "specifierRange": range,
        "importAttributes": { "known": { "type": "json" } },
      },
    ]);
    bucket
      .upload(
        "@scope/foo/1.2.3_meta.json".into(),
        UploadTaskBody::Bytes(serde_json::to_vec(&meta).unwrap().into()),
        S3UploadOptions {
          content_type: Some("application/json".into()),
          cache_control: None,
          gzip_encoded: false,
        },
      )
      .await
      .unwrap();

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/bar/versions/1.2.3/dependencies/graph")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependencyGraphItem> = resp.expect_ok().await;
    let errors = deps
      .iter()
      .filter_map(|dep| match &dep.dependency {
        super::DependencyKind::Error { error } => Some(error.as_str()),
        _ => None,
      })
      .collect::<Vec<_>>();
    assert_eq!(
      errors,
      vec![
        "Module not found \"http://jsr-tests.test/node_modules/undici/index.d.ts\".",
        "JSR package version not found: other/pkg@1.0.0",
        "Importing JSR packages via HTTPS specifiers for type checking is not supported for performance reasons. If you would like types, import via a `jsr:` specifier instead or else use a non-statically analyzable dynamic import.\n  Importing: http://jsr-tests.test/other/pkg/1.0.0/mod.ts",
        "Module not found \"https://deno.land/std@0.200.0/path/mod.ts\".",
        "Unsupported module \"http://jsr-tests.test/@scope/foo/meta.json\"",
      ],
      "{deps:?}"
    );
    let foo = deps
      .iter()
      .find(|dep| matches!(dep.dependency, super::DependencyKind::Jsr { .. }))
      .unwrap();
    assert_eq!(foo.children.len(), 5, "{deps:?}");
  }

  #[tokio::test]
  async fn package_delete() {
    let mut t: TestSetup = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();

    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let url = format!("/api/scopes/{}/packages/{}", scope, name);
    let mut resp = t.http().delete(url).call().await.unwrap();
    resp.expect_ok_no_content().await;
  }

  #[tokio::test]
  async fn package_delete_not_admin() {
    let mut t: TestSetup = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    t.db()
      .add_scope_invite(
        &t.user1.user.id,
        false,
        NewScopeInvite {
          target_user_id: t.user2.user.id,
          requesting_user_id: t.user1.user.id,
          scope: &scope,
        },
      )
      .await
      .unwrap();
    t.db()
      .accept_scope_invite(&t.user2.user.id, &scope)
      .await
      .unwrap();

    let name = PackageName::try_from("foo").unwrap();

    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let url = format!("/api/scopes/{}/packages/{}", scope, name);
    let token = t.user2.token.clone();
    let mut resp = t
      .http()
      .delete(url)
      .token(Some(&token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeAdmin")
      .await;
  }

  #[tokio::test]
  async fn package_delete_not_member() {
    let mut t: TestSetup = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();

    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let url = format!("/api/scopes/{}/packages/{}", scope, name);
    let token = t.user3.token.clone();
    let mut resp = t
      .http()
      .delete(url)
      .token(Some(&token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeMember")
      .await;
  }

  #[tokio::test]
  async fn package_delete_not_empty() {
    let mut t: TestSetup = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();

    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("ok"),
      &name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let url = format!("/api/scopes/{}/packages/{}", scope, name);
    let mut resp = t.http().delete(url).call().await.unwrap();
    resp
      .expect_err_code(StatusCode::CONFLICT, "packageNotEmpty")
      .await;
  }

  #[tokio::test]
  async fn package_delete_is_publishing() {
    let mut t: TestSetup = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();

    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let version = Version::try_from("1.2.3").unwrap();
    let config_file = PackagePath::try_from("/jsr.json").unwrap();
    t.db()
      .create_publishing_task(NewPublishingTask {
        user_id: Some(t.user1.user.id),
        package_scope: &scope,
        package_name: &name,
        package_version: &version,
        config_file: &config_file,
      })
      .await
      .unwrap();

    let url = format!("/api/scopes/{}/packages/{}", scope, name);
    let mut resp = t.http().delete(url).call().await.unwrap();
    resp
      .expect_err_code(StatusCode::CONFLICT, "packageNotEmpty")
      .await;
  }

  #[tokio::test]
  async fn archive_package() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();

    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(!package.is_archived);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "isArchived": true
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.is_archived);

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "description": "foo"
      }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "packageArchived")
      .await;

    let data = create_mock_tarball("ok");
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .body(Body::from(data))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "packageArchived")
      .await;

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({
        "isArchived": false
      }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(!package.is_archived);
  }

  #[tokio::test]
  async fn private_package_access() {
    let mut t = TestSetup::new().await;

    let scope = t.scope.scope.clone();
    let name = PackageName::try_from("foo").unwrap();
    let res = t
      .ephemeral_database
      .create_package(&scope, &name)
      .await
      .unwrap();
    assert!(matches!(res, CreatePackageResult::Ok(_)));

    // Only scope admins may toggle visibility, and only before publishing.
    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({ "isPrivate": true }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.is_private);

    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("ok"),
      &name,
      &Version::try_from("1.2.3").unwrap(),
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // The scope member sees the package.
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.is_private);

    // Anonymous callers see a 404, indistinguishable from a missing package.
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .token(None)
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    // So do authenticated non-members.
    let user2_token = t.user2.token.clone();
    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo")
      .token(Some(&user2_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
      .await;

    // The same masking applies to versions, docs, and the source browser.
    for path in [
      "/api/scopes/scope/packages/foo/versions",
      "/api/scopes/scope/packages/foo/versions/1.2.3",
      "/api/scopes/scope/packages/foo/versions/1.2.3/source?path=/",
      "/api/scopes/scope/packages/foo/check-access",
    ] {
      let mut resp = t.http().get(path).token(None).call().await.unwrap();
      resp
        .expect_err_code(StatusCode::NOT_FOUND, "packageNotFound")
        .await;
    }

    // check-access succeeds for the scope member.
    let resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/check-access")
      .call()
      .await
      .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    for path in [
      "/api/scopes/scope/packages/foo/versions/1.2.3/docs",
      "/api/scopes/scope/packages/foo/versions/1.2.3/docs/search",
      "/api/scopes/scope/packages/foo/versions/1.2.3/dependencies/graph",
    ] {
      let resp = t.http().get(path).call().await.unwrap();
      assert_eq!(resp.status(), StatusCode::OK, "{path}");
      assert!(resp.headers().get("x-jsr-cache-shared").is_none(), "{path}");
      let cache_control = resp
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap();
      assert!(cache_control.starts_with("private"), "{path}");

      let resp = t.http().get(path).token(None).call().await.unwrap();
      assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
      assert!(resp.headers().get("x-jsr-cache-shared").is_none(), "{path}");
    }

    let meta_path = shared::s3_paths::package_metadata(&scope, &name);
    assert!(
      t.buckets
        .modules_bucket
        .download(meta_path.clone().into())
        .await
        .unwrap()
        .is_none()
    );
    assert!(
      t.buckets
        .modules_private_bucket
        .download(meta_path.into())
        .await
        .unwrap()
        .is_some()
    );
    let version_meta_path = shared::s3_paths::version_metadata(
      &scope,
      &name,
      &Version::try_from("1.2.3").unwrap(),
    );
    assert!(
      t.buckets
        .modules_bucket
        .download(version_meta_path.clone().into())
        .await
        .unwrap()
        .is_none()
    );
    assert!(
      t.buckets
        .modules_private_bucket
        .download(version_meta_path.into())
        .await
        .unwrap()
        .is_some()
    );

    let bar_name = PackageName::try_from("bar").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &bar_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Failure, "{:?}", task);
    assert_eq!(task.error.unwrap().code, "privateJsrDependency");

    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/bar")
      .body_json(json!({ "isPrivate": true }))
      .call()
      .await
      .unwrap();
    let package: ApiPackage = resp.expect_ok().await;
    assert!(package.is_private);

    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &bar_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/bar/versions/1.2.3/dependencies/graph")
      .call()
      .await
      .unwrap();
    let graph: Vec<ApiDependencyGraphItem> = resp.expect_ok().await;
    assert!(
      !graph.iter().any(|item| matches!(
        item.dependency,
        super::DependencyKind::Error { .. }
      )),
      "{graph:?}"
    );
    let foo = graph
      .iter()
      .find(|item| {
        matches!(
          &item.dependency,
          super::DependencyKind::Jsr { scope, package, version, .. }
            if scope == "scope" && package == "foo" && version == "1.2.3"
        )
      })
      .expect("foo is in the graph");
    assert!(foo.size.is_some(), "{graph:?}");

    // Visibility can no longer be toggled now that a version is published.
    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({ "isPrivate": false }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(
        StatusCode::CONFLICT,
        "packageVisibilityChangeNotAllowed",
      )
      .await;
  }

  #[tokio::test]
  async fn package_source() {
    let mut t: TestSetup = TestSetup::new().await;

    let task = process_tarball_setup(&t, create_mock_tarball("deep")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    let url = format!(
      "/api/scopes/{}/packages/{}/versions/{}/source?path=/",
      task.package_scope, task.package_name, task.package_version
    );
    let mut resp = t.http().get(url).call().await.unwrap();
    let body = resp.expect_ok::<ApiPackageVersionSource>().await;

    let ApiSource::Dir { entries } = body.source else {
      panic!();
    };

    assert_eq!(
      entries,
      vec![
        ApiSourceDirEntry {
          name: "a".to_string(),
          size: 29,
          kind: ApiSourceDirEntryKind::Dir,
        },
        ApiSourceDirEntry {
          name: "b".to_string(),
          size: 14,
          kind: ApiSourceDirEntryKind::Dir,
        },
        ApiSourceDirEntry {
          name: "bin.bin".to_string(),
          size: 1000,
          kind: ApiSourceDirEntryKind::File,
        },
        ApiSourceDirEntry {
          name: "jsr.json".to_string(),
          size: 93,
          kind: ApiSourceDirEntryKind::File,
        },
        ApiSourceDirEntry {
          name: "mod.ts".to_string(),
          size: 124,
          kind: ApiSourceDirEntryKind::File,
        }
      ]
    );

    let url = format!(
      "/api/scopes/{}/packages/{}/versions/{}/source?path=/mod.ts",
      task.package_scope, task.package_name, task.package_version
    );
    let mut resp = t.http().get(url).call().await.unwrap();
    let body = resp.expect_ok::<ApiPackageVersionSource>().await;

    let ApiSource::File {
      size,
      content,
      rendered,
      truncated,
      ..
    } = body.source
    else {
      panic!();
    };

    assert!(!truncated);

    assert_eq!(size, 124);
    assert_eq!(content.map(|content| content.len()), Some(124));
    assert!(rendered.is_none());

    let url = format!(
      "/api/scopes/{}/packages/{}/versions/{}/source?path=/bin.bin",
      task.package_scope, task.package_name, task.package_version
    );
    let mut resp = t.http().get(url).call().await.unwrap();
    let body = resp.expect_ok::<ApiPackageVersionSource>().await;

    let ApiSource::File {
      size,
      content,
      links,
      rendered,
      truncated,
    } = body.source
    else {
      panic!();
    };

    assert!(!truncated);

    assert_eq!(size, 1000);
    assert!(content.is_none());
    assert!(links.is_empty());
    assert!(rendered.is_none());
  }

  #[test]
  fn trim_source_view_keeps_small_files_whole() {
    assert_eq!(super::trim_source_view("a\nb", 3), "a\nb");
  }

  #[test]
  fn trim_source_view_cuts_at_the_last_full_line() {
    assert_eq!(super::trim_source_view("one\ntwo\nthree", 10), "one\ntwo\n");
  }

  #[test]
  fn trim_source_view_without_newline_respects_char_boundaries() {
    assert_eq!(super::trim_source_view("aé", 2), "a");
  }

  #[tokio::test]
  async fn metrics() {
    let mut t: TestSetup = TestSetup::new().await;
    let mut resp = t.unauthed_http().get("/api/metrics").call().await.unwrap();
    let body = resp.expect_ok::<ApiMetrics>().await;

    assert_eq!(0, body.packages);
    assert_eq!(0, body.packages_1d);
    assert_eq!(0, body.packages_7d);
    assert_eq!(0, body.packages_30d);

    assert_eq!(5, body.users);
    assert_eq!(5, body.users_1d);
    assert_eq!(5, body.users_7d);
    assert_eq!(5, body.users_30d);

    assert_eq!(0, body.package_versions);
    assert_eq!(0, body.package_versions_1d);
    assert_eq!(0, body.package_versions_7d);
    assert_eq!(0, body.package_versions_30d);
  }

  #[tokio::test]
  async fn publishing_tasks_list() {
    let mut t = TestSetup::new().await;
    let scope_name = ScopeName::try_from("scope").unwrap();
    let package_name = PackageName::try_from("foo").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("name_mismatch"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Failure);

    let tasks = t
      .ephemeral_database
      .list_publishing_tasks_for_package(&scope_name, &package_name)
      .await
      .unwrap();
    assert_eq!(tasks.len(), 1);

    t.http()
      .delete(format!(
        "/api/scopes/{}/packages/{}",
        scope_name, package_name
      ))
      .call()
      .await
      .unwrap();

    t.db()
      .create_package(&scope_name, &package_name)
      .await
      .unwrap();

    let task2 = process_tarball_setup2(
      &t,
      create_mock_tarball("ok"),
      &package_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task2.status, PublishingTaskStatus::Success);

    let tasks = t
      .ephemeral_database
      .list_publishing_tasks_for_package(&scope_name, &package_name)
      .await
      .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].0.id, task2.id);
  }

  #[tokio::test]
  async fn delete_version() {
    let mut t = TestSetup::new().await;
    let admin_token = t.user1.token.clone();
    let member_token = t.user2.token.clone();
    let non_member_token = t.user3.token.clone();
    let staff_token = t.staff_user.token.clone();

    let scope_name = t.scope.scope.clone();
    let foo_name = PackageName::try_from("foo").unwrap();

    t.db()
      .add_user_to_scope(NewScopeMember {
        scope: &scope_name,
        user_id: t.user2.user.id,
        is_admin: false,
      })
      .await
      .unwrap();

    let task = process_tarball_setup(&t, create_mock_tarball("ok")).await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // deleting a version that does not exist is a 404
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/0.0.1")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packageVersionNotFound")
      .await;

    // publish bar@1.2.3, which depends on jsr:@scope/foo@1
    let bar_name = PackageName::try_from("bar").unwrap();
    let version = Version::try_from("1.2.3").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("depends_on_ok"),
      &bar_name,
      &version,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // foo@1.2.3 is matched by bar's `@1` constraint, so it cannot be deleted,
    // not even by staff with sudo
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.2.3")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "deleteVersionHasDependents")
      .await;
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.2.3")
      .token(Some(&staff_token))
      .sudo(true)
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "deleteVersionHasDependents")
      .await;

    // publish foo@1.3.0, which is also matched by bar's `@1` constraint
    let version13 = Version::try_from("1.3.0").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("ok3"),
      &foo_name,
      &version13,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // with foo@1.2.3 yanked, foo@1.3.0 is the only non-yanked version that
    // bar's `@1` constraint can resolve to, so it cannot be deleted
    let version = Version::try_from("1.2.3").unwrap();
    t.db()
      .yank_package_version(
        &t.user1.user.id,
        false,
        &scope_name,
        &foo_name,
        &version,
        true,
      )
      .await
      .unwrap();
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.3.0")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "deleteVersionHasDependents")
      .await;

    // once foo@1.2.3 is unyanked, bar's `@1` constraint can resolve to it, so
    // foo@1.3.0 can be deleted even though bar depends on `@1`
    t.db()
      .yank_package_version(
        &t.user1.user.id,
        false,
        &scope_name,
        &foo_name,
        &version,
        false,
      )
      .await
      .unwrap();
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.3.0")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp.expect_ok_no_content().await;

    // publish foo@2.0.0, which is not matched by bar's `@1` constraint
    let version2 = Version::try_from("2.0.0").unwrap();
    let task = process_tarball_setup2(
      &t,
      create_mock_tarball("ok2"),
      &foo_name,
      &version2,
      false,
    )
    .await;
    assert_eq!(task.status, PublishingTaskStatus::Success, "{:?}", task);

    // only scope admins may delete versions
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/2.0.0")
      .token(Some(&member_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeAdmin")
      .await;
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/2.0.0")
      .token(Some(&non_member_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeMember")
      .await;
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/2.0.0")
      .token(Some(&staff_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeMember")
      .await;

    // a version with too many downloads cannot be deleted by a scope admin
    let time_bucket = Utc::now() - chrono::Duration::hours(48);
    t.db()
      .insert_download_entries(vec![VersionDownloadCount {
        scope: scope_name.clone(),
        package: foo_name.clone(),
        version: version2.clone(),
        time_bucket,
        kind: DownloadKind::JsrMeta,
        count: 10,
      }])
      .await
      .unwrap();
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/2.0.0")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "deleteVersionTooManyDownloads")
      .await;

    // lower the download count below the threshold again
    t.db()
      .insert_download_entries(vec![VersionDownloadCount {
        scope: scope_name.clone(),
        package: foo_name.clone(),
        version: version2.clone(),
        time_bucket,
        kind: DownloadKind::JsrMeta,
        count: 5,
      }])
      .await
      .unwrap();

    // the npm tarball for foo@2.0.0 exists before deletion
    let npm_tarballs = t
      .db()
      .list_npm_tarballs_for_version(&scope_name, &foo_name, &version2)
      .await
      .unwrap();
    assert!(!npm_tarballs.is_empty());
    let npm_tarball_paths = npm_tarballs
      .iter()
      .map(|tarball| {
        shared::s3_paths::npm_tarball_path(
          &scope_name,
          &foo_name,
          &version2,
          tarball.revision as u32,
        )
      })
      .collect::<Vec<_>>();
    for path in &npm_tarball_paths {
      let obj = t.buckets.npm_bucket.download(path.as_str().into()).await;
      assert!(obj.unwrap().is_some(), "{path} missing before delete");
    }

    // now a scope admin can delete foo@2.0.0
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/2.0.0")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp.expect_ok_no_content().await;

    let version = t
      .db()
      .get_package_version(&scope_name, &foo_name, &version2)
      .await
      .unwrap();
    assert!(version.is_none());
    for path in &npm_tarball_paths {
      let obj = t.buckets.npm_bucket.download(path.as_str().into()).await;
      assert!(obj.unwrap().is_none(), "{path} present after delete");
    }

    // a version published more than 24 hours ago cannot be deleted by a scope
    // admin
    let version = Version::try_from("1.2.3").unwrap();
    t.db()
      .set_package_version_created_at_for_test(
        &scope_name,
        &foo_name,
        &version,
        Utc::now() - chrono::Duration::hours(25),
      )
      .await
      .unwrap();
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.2.3")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "deleteVersionTooOld")
      .await;

    // delete the dependent bar@1.2.3 (fresh, no dependents, no downloads)
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/bar/versions/1.2.3")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp.expect_ok_no_content().await;

    // foo@1.2.3 is still too old for a scope admin, but staff with sudo
    // bypasses the age and download restrictions
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.2.3")
      .token(Some(&admin_token))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "deleteVersionTooOld")
      .await;
    let mut resp = t
      .http()
      .delete("/api/scopes/scope/packages/foo/versions/1.2.3")
      .token(Some(&staff_token))
      .sudo(true)
      .call()
      .await
      .unwrap();
    resp.expect_ok_no_content().await;

    // the publishing task for a deleted version survives, so the version
    // cannot be re-published
    let CreatePublishingTaskResult::Exists((task, _)) = t
      .db()
      .create_publishing_task(NewPublishingTask {
        user_id: Some(t.user1.user.id),
        package_scope: &scope_name,
        package_name: &foo_name,
        package_version: &version,
        config_file: &PackagePath::try_from("/jsr.json").unwrap(),
      })
      .await
      .unwrap()
    else {
      panic!("expected the old publishing task to block re-publishing");
    };
    assert_eq!(task.status, PublishingTaskStatus::Success);
  }

  #[tokio::test]
  async fn test_package_dependencies_with_fallback() {
    let fallback = FakeFallbackRegistry::start().await;
    let mut t = TestSetup::with_fallback_registry(Some(fallback.url())).await;

    let bytes = create_mock_tarball("fallback_import");
    let task = process_tarball_setup2(
      &t,
      bytes,
      &PackageName::try_from("fallback-test").unwrap(),
      &Version::try_from("1.0.0").unwrap(),
      false,
    )
    .await;
    assert_eq!(
      task.status,
      PublishingTaskStatus::Success,
      "publishing task failed: {task:#?}"
    );

    let mut resp = t
      .http()
      .get(
        "/api/scopes/scope/packages/fallback-test/versions/1.0.0/dependencies",
      )
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependency> = resp.expect_ok().await;
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0].kind, ApiDependencyKind::Jsr);
    assert_eq!(deps[0].name, "@std/assert");
    assert_eq!(deps[0].fallback_url, Some(fallback.url().to_string()));
  }

  #[tokio::test]
  async fn test_package_dependencies_graph_with_fallback() {
    let fallback = FakeFallbackRegistry::start().await;
    let mut t = TestSetup::with_fallback_registry(Some(fallback.url())).await;

    let bytes = create_mock_tarball("fallback_import");
    let task = process_tarball_setup2(
      &t,
      bytes,
      &PackageName::try_from("fallback-test").unwrap(),
      &Version::try_from("1.0.0").unwrap(),
      false,
    )
    .await;
    assert_eq!(
      task.status,
      PublishingTaskStatus::Success,
      "publishing task failed: {task:#?}"
    );

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/fallback-test/versions/1.0.0/dependencies/graph")
      .call()
      .await
      .unwrap();
    let deps: Vec<ApiDependencyGraphItem> = resp.expect_ok().await;

    // Find the JSR dependency in the graph
    let jsr_dep = deps
      .iter()
      .find(|d| matches!(&d.dependency, super::DependencyKind::Jsr { .. }))
      .expect("should have a JSR dependency");

    match &jsr_dep.dependency {
      super::DependencyKind::Jsr {
        scope,
        package,
        fallback_url,
        ..
      } => {
        assert_eq!(scope, "std");
        assert_eq!(package, "assert");
        assert_eq!(fallback_url, &Some(fallback.url().to_string()));
      }
      _ => panic!("expected JSR dependency"),
    }
  }

  // Publishing over HTTP: these exercise the api endpoint in front of the
  // publish task, so they live here rather than with the task.

  #[tokio::test]
  async fn payload_too_large() {
    let body = Body::from(vec![0; MAX_PUBLISH_TARBALL_SIZE as usize + 10]);

    let mut t = TestSetup::new().await;
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .body(body)
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(
        StatusCode::PAYLOAD_TOO_LARGE,
        "tarballSizeLimitExceeded",
      )
      .await;
  }

  #[tokio::test]
  async fn payload_too_large_stream() {
    // Convert the Vec<u8> into a hyper Body with chunked transfer encoding
    let body = Body::from_stream(tokio_stream::once(Ok::<_, std::io::Error>(
      vec![0; MAX_PUBLISH_TARBALL_SIZE as usize + 10],
    )));

    let mut t = TestSetup::new().await;
    let name = PackageName::new("foo".to_owned()).unwrap();
    t.db().create_package(&t.scope.scope, &name).await.unwrap();
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .body(body)
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(
        StatusCode::PAYLOAD_TOO_LARGE,
        "tarballSizeLimitExceeded",
      )
      .await;

    // The rejected upload must not leave a `pending` task behind that blocks
    // publishing this version again (jsr-io/jsr#1554).
    let body = Body::from_stream(tokio_stream::once(Ok::<_, std::io::Error>(
      create_mock_tarball("ok"),
    )));
    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .body(body)
      .call()
      .await
      .unwrap();
    resp.expect_ok::<ApiPublishingTask>().await;
  }

  #[tokio::test]
  async fn stream_success() {
    let mut t = TestSetup::new().await;
    let name = PackageName::new("foo".to_owned()).unwrap();
    t.db().create_package(&t.scope.scope, &name).await.unwrap();

    let data = create_mock_tarball("ok");

    // Convert the Vec<u8> into a hyper Body with chunked transfer encoding
    let body_stream = tokio_stream::once(Ok::<_, std::io::Error>(data));
    let body = Body::from_stream(body_stream);

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .body(body)
      .call()
      .await
      .unwrap();
    let _task = resp.expect_ok::<ApiPublishingTask>().await;
    // todo: await task completion
  }

  #[tokio::test]
  async fn not_allowed() {
    let mut t = TestSetup::new().await;

    let data = create_mock_tarball("ok");

    // Convert the Vec<u8> into a hyper Body with chunked transfer encoding
    let body_stream = tokio_stream::once(Ok::<_, std::io::Error>(data));
    let body = Body::from_stream(body_stream);

    let token = t.user2.token.clone();

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .token(Some(&token))
      .body(body)
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "actorNotScopeMember")
      .await;
  }

  #[tokio::test]
  async fn only_from_ci() {
    let mut t = TestSetup::new().await;

    let data = create_mock_tarball("ok");

    t.db()
      .scope_set_require_publishing_from_ci(
        &t.user1.user.id,
        false,
        &t.scope.scope,
        true,
      )
      .await
      .unwrap();

    let token = t.user2.token.clone();

    let mut resp: hyper::Response<Body> = t
      .http()
      .post("/api/scopes/scope/packages/foo/versions/1.2.3?config=/jsr.json")
      .gzip()
      .token(Some(&token))
      .body(Body::from(data))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "scopeRequiresPublishingFromCi")
      .await;
  }
}
