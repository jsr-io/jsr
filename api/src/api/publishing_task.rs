// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use std::borrow::Cow;

use crate::RegistryUrl;
use crate::iam::ReqIamExt;
use crate::router::RequestExt;
use crate::task_dispatch::TaskDispatch;
use axum::Router;
use axum::body::Body;
use axum::routing::get;
use axum::routing::post;
use hyper::Request;
use shared::PublishQueue;
use shared::db::PublishDecisionResult;
use shared::emails;
use shared::emails::EmailArgs;
use shared::emails::EmailQueue;
use shared::emails::EmailSender;
use shared::errors::SharedError;
use shared::ids::PackagePath;
use shared::models::PublishApprovers;
use shared::models::PublishDecision;
use shared::models::PublishingTask;
use shared::models::PublishingTaskStatus;
use shared::s3::Buckets;
use shared::s3::PublicBucket;
use tracing::Instrument;
use tracing::Span;
use tracing::error;
use tracing::field;
use tracing::instrument;
use uuid::Uuid;

use crate::util;
use crate::util::ApiResult;
use crate::util::RequestIdExt;
use crate::util::decode_json;
use shared::db::Database;

use super::ApiError;
use super::ApiPublishApproval;
use super::ApiPublishApprovals;
use super::ApiPublishDecisionRequest;
use super::ApiPublishingTask;
use super::ApiSource;
use super::ApiStagedSource;

pub const CLIENT_FEATURES_HEADER: &str = "x-jsr-client-features";

pub fn supports_staged_publishing(req: &Request<Body>) -> bool {
  req
    .headers()
    .get_all(CLIENT_FEATURES_HEADER)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .flat_map(|value| value.split(','))
    .any(|feature| feature.trim() == "staged-publishing")
}

pub fn publishing_task_router() -> Router {
  Router::new()
    // Never cache: `deno publish` polls this for live status, and a cached
    // non-terminal status would make it hang until the entry expired.
    .route(
      "/{publishing_task_id}",
      get(util::no_store(util::json(get_handler))),
    )
    .route(
      "/{publishing_task_id}/approval",
      get(util::no_store(util::auth(util::json(get_approval_handler)))),
    )
    .route(
      "/{publishing_task_id}/approval",
      post(util::auth(util::json(decide_handler))),
    )
    .route(
      "/{publishing_task_id}/approval/source",
      get(util::no_store(util::auth(util::json(
        get_staged_source_handler,
      )))),
    )
    .route(
      "/{publishing_task_id}/discard",
      post(util::auth(util::json(discard_handler))),
    )
}

#[instrument(
  name = "GET /api/publishing_tasks/:publishing_task_id",
  skip(req),
  fields(publishing_task_id)
)]
pub async fn get_handler(req: Request<Body>) -> ApiResult<ApiPublishingTask> {
  let publishing_task_id = req.param_uuid("publishing_task_id")?;
  Span::current()
    .record("publishing_task_id", field::display(&publishing_task_id));

  let db = req.data::<Database>().unwrap();
  let registry_url = &req.data::<RegistryUrl>().unwrap().0;

  let publishing_task = db
    .get_publishing_task(publishing_task_id)
    .await?
    .ok_or(ApiError::PublishNotFound)?;
  let is_rejected = publishing_task.0.status == PublishingTaskStatus::Rejected;

  let mut task = ApiPublishingTask::from(publishing_task);
  if is_rejected {
    let rejected_by = db
      .list_publish_approvals(task.id)
      .await?
      .into_iter()
      .filter(|(approval, _)| approval.decision == PublishDecision::Reject)
      .map(|(_, user)| user.name)
      .collect::<Vec<_>>();
    let by = if rejected_by.is_empty() {
      String::new()
    } else {
      format!(" by {}", rejected_by.join(", "))
    };
    task.error = Some(super::ApiPublishingTaskError {
      code: "publishRejected".to_string(),
      message: format!(
        "@{}/{}@{} was rejected{by} and will not be published. This version number can't be used again, so publish a new version instead. See {}status/{}",
        task.package_scope,
        task.package_name,
        task.package_version,
        registry_url,
        task.id
      ),
    });
  }

  Ok(task.for_client(supports_staged_publishing(&req), registry_url.as_str()))
}

async fn is_eligible(
  db: &Database,
  task: &PublishingTask,
  user_id: Uuid,
) -> Result<bool, ApiError> {
  let Some(policy) = &task.approval_policy else {
    return Ok(false);
  };
  if policy.exclude_author && task.user_id == Some(user_id) {
    return Ok(false);
  }
  let Some(member) = db.get_scope_member(&task.package_scope, user_id).await?
  else {
    return Ok(false);
  };
  Ok(member.is_admin || policy.approvers == PublishApprovers::Members)
}

#[instrument(
  name = "GET /api/publishing_tasks/:publishing_task_id/approval",
  skip(req),
  fields(publishing_task_id)
)]
pub async fn get_approval_handler(
  req: Request<Body>,
) -> ApiResult<ApiPublishApprovals> {
  let publishing_task_id = req.param_uuid("publishing_task_id")?;
  Span::current()
    .record("publishing_task_id", field::display(&publishing_task_id));

  let db = req.data::<Database>().unwrap();

  let (task, user) = db
    .get_publishing_task(publishing_task_id)
    .await?
    .ok_or(ApiError::PublishNotFound)?;

  let iam = req.iam();
  let (viewer, _) = iam.check_scope_write_access(&task.package_scope).await?;
  let viewer_id = viewer.id;
  let viewer_is_admin = db
    .get_scope_member(&task.package_scope, viewer_id)
    .await?
    .is_some_and(|member| member.is_admin);

  let mut decisions = Vec::new();
  for (approval, user) in db.list_publish_approvals(task.id).await? {
    let eligible = is_eligible(db, &task, approval.user_id).await?
      && Some(&approval.tarball_hash) == task.tarball_hash.as_ref();
    decisions.push(ApiPublishApproval {
      user: user.into(),
      decision: approval.decision,
      tarball_hash: approval.tarball_hash,
      eligible,
      created_at: approval.created_at,
      updated_at: approval.updated_at,
    });
  }

  let staged = db.get_staged_version(task.id).await?;
  let has_provenance = staged
    .as_ref()
    .is_some_and(|staged| staged.rekor_log_id.is_some());
  let files = staged.map(|staged| staged.files).unwrap_or_default();

  let is_staged = task.status == PublishingTaskStatus::Staged;
  let can_decide = is_staged && is_eligible(db, &task, viewer_id).await?;
  let can_discard =
    is_staged && (viewer_is_admin || task.user_id == Some(viewer_id));

  Ok(ApiPublishApprovals {
    task: (task, user).into(),
    decisions,
    files,
    has_provenance,
    can_decide,
    can_discard,
  })
}

#[instrument(
  name = "GET /api/publishing_tasks/:publishing_task_id/approval/source",
  skip(req),
  fields(publishing_task_id, path)
)]
pub async fn get_staged_source_handler(
  req: Request<Body>,
) -> ApiResult<ApiStagedSource> {
  let publishing_task_id = req.param_uuid("publishing_task_id")?;
  let path = req.query("path").cloned().unwrap_or("/".to_string());
  Span::current()
    .record("publishing_task_id", field::display(&publishing_task_id));
  Span::current().record("path", field::display(&path));

  let db = req.data::<Database>().unwrap();
  let buckets = req.data::<Buckets>().unwrap();

  let (task, _) = db
    .get_publishing_task(publishing_task_id)
    .await?
    .ok_or(ApiError::PublishNotFound)?;
  req
    .iam()
    .check_scope_write_access(&task.package_scope)
    .await?;

  let staged = db
    .get_staged_version(task.id)
    .await?
    .ok_or(ApiError::PackagePathNotFound)?;

  let path_buf = std::path::PathBuf::from(&path);
  let source = if staged.files.iter().any(|file| *file.path == *path) {
    let package_path = PackagePath::try_from(path.as_str()).map_err(|err| {
      let msg = format!("failed to parse path parameter 'path': {err}").into();
      SharedError::MalformedRequest { msg }
    })?;
    let key = shared::s3_paths::file_path(
      &task.package_scope,
      &task.package_name,
      &task.package_version,
      &package_path,
    );
    let (bucket, key) =
      buckets.upload_target(Some(task.id), PublicBucket::Modules, key);
    let file = bucket
      .download(key.into())
      .await?
      .ok_or(ApiError::PackagePathNotFound)?;
    let (size, text, truncated) = super::package::source_text(&file);
    let rendered = if super::package::is_markdown(&path_buf) {
      let repo = db
        .get_package(&task.package_scope, &task.package_name)
        .await?
        .and_then(|(_, repo, _)| repo);
      text.and_then(|md| {
        crate::docs::render_markdown_file(
          md,
          &task.package_scope,
          &task.package_name,
          &task.package_version,
          repo,
          &path,
        )
      })
    } else {
      None
    };
    ApiSource::File {
      size,
      content: text.map(str::to_owned),
      links: Vec::new(),
      rendered,
      truncated,
    }
  } else {
    super::package::source_dir(
      staged
        .files
        .iter()
        .map(|file| (&*file.path, file.size as usize)),
      &path_buf,
    )?
  };

  Ok(ApiStagedSource {
    comrak_css: Cow::Borrowed(deno_doc::html::comrak::COMRAK_STYLESHEET),
    script: Cow::Borrowed(deno_doc::html::SCRIPT_JS),
    source,
  })
}

#[instrument(
  name = "POST /api/publishing_tasks/:publishing_task_id/approval",
  skip(req),
  fields(publishing_task_id)
)]
pub async fn decide_handler(
  mut req: Request<Body>,
) -> ApiResult<ApiPublishingTask> {
  let publishing_task_id = req.param_uuid("publishing_task_id")?;
  Span::current()
    .record("publishing_task_id", field::display(&publishing_task_id));

  let body: ApiPublishDecisionRequest = decode_json(&mut req).await?;

  let db = req.data::<Database>().unwrap();
  let iam = req.iam();
  let user = iam.check_interactive_user_access()?;
  let user_id = user.id;
  let user_name = user.name.clone();

  let task = match db
    .decide_publish_approval(publishing_task_id, user_id, body.decision)
    .await?
  {
    PublishDecisionResult::NotFound => return Err(ApiError::PublishNotFound),
    PublishDecisionResult::NotEligible => {
      return Err(ApiError::NotPublishApprover);
    }
    PublishDecisionResult::NotStaged(task) => {
      return Err(not_staged(&task));
    }
    PublishDecisionResult::Decided(task) => task,
  };

  after_decision(
    db,
    req.data::<PublishQueue>().unwrap(),
    req.data::<TaskDispatch>().unwrap(),
    req.data::<Option<EmailSender>>().unwrap().as_ref(),
    req.data::<EmailQueue>().unwrap(),
    &req.data::<RegistryUrl>().unwrap().0,
    &task,
    &user_name,
  )
  .await?;

  let task = db
    .get_publishing_task(task.id)
    .await?
    .ok_or(ApiError::PublishNotFound)?;
  Ok(task.into())
}

#[instrument(
  name = "POST /api/publishing_tasks/:publishing_task_id/discard",
  skip(req),
  fields(publishing_task_id)
)]
pub async fn discard_handler(
  req: Request<Body>,
) -> ApiResult<ApiPublishingTask> {
  let publishing_task_id = req.param_uuid("publishing_task_id")?;
  Span::current()
    .record("publishing_task_id", field::display(&publishing_task_id));

  let db = req.data::<Database>().unwrap();
  let iam = req.iam();
  let user = iam.check_interactive_user_access()?;
  let user_id = user.id;
  let user_name = user.name.clone();

  let (task, _) = db
    .get_publishing_task(publishing_task_id)
    .await?
    .ok_or(ApiError::PublishNotFound)?;
  let is_admin = db
    .get_scope_member(&task.package_scope, user_id)
    .await?
    .is_some_and(|member| member.is_admin);
  if !is_admin && task.user_id != Some(user_id) {
    return Err(ApiError::NotPublishApprover);
  }

  let task = match db
    .discard_staged_publishing_task(publishing_task_id, user_id)
    .await?
  {
    PublishDecisionResult::NotFound => return Err(ApiError::PublishNotFound),
    PublishDecisionResult::NotEligible => {
      return Err(ApiError::NotPublishApprover);
    }
    PublishDecisionResult::NotStaged(task) => {
      return Err(not_staged(&task));
    }
    PublishDecisionResult::Decided(task) => task,
  };

  after_decision(
    db,
    req.data::<PublishQueue>().unwrap(),
    req.data::<TaskDispatch>().unwrap(),
    req.data::<Option<EmailSender>>().unwrap().as_ref(),
    req.data::<EmailQueue>().unwrap(),
    &req.data::<RegistryUrl>().unwrap().0,
    &task,
    &user_name,
  )
  .await?;

  let task = db
    .get_publishing_task(task.id)
    .await?
    .ok_or(ApiError::PublishNotFound)?;
  Ok(task.into())
}

fn not_staged(task: &PublishingTask) -> ApiError {
  let status = serde_json::to_value(super::ApiPublishingTaskStatus::from(
    task.status.clone(),
  ))
  .ok()
  .and_then(|value| value.as_str().map(str::to_owned))
  .unwrap_or_default();
  ApiError::PublishNotStaged { status }
}

#[allow(clippy::too_many_arguments)]
async fn after_decision(
  db: &Database,
  publish_queue: &PublishQueue,
  task_dispatch: &TaskDispatch,
  email_sender: Option<&EmailSender>,
  email_queue: &EmailQueue,
  registry_url: &url::Url,
  task: &PublishingTask,
  decided_by: &str,
) -> Result<(), ApiError> {
  let approved = match task.status {
    PublishingTaskStatus::Processed => true,
    PublishingTaskStatus::Rejected => false,
    _ => return Ok(()),
  };

  if approved {
    if let Some(queue) = &publish_queue.0 {
      let body = serde_json::to_vec(&task.id).unwrap();
      queue.send(body.into()).await?;
    } else {
      let task_dispatch = task_dispatch.clone();
      let publishing_task_id = task.id;
      util::spawn_background(
        async move {
          if let Err(err) = task_dispatch.publish(publishing_task_id).await {
            error!("publish of {publishing_task_id} failed: {err:?}");
          }
        }
        .instrument(Span::current()),
      );
    }
  }

  let (Some(email_sender), Some(publisher_id)) = (email_sender, task.user_id)
  else {
    return Ok(());
  };
  let Some(publisher) = db.get_user(publisher_id).await? else {
    return Ok(());
  };
  let Some(email) = publisher.email else {
    return Ok(());
  };
  let version = task.package_version.to_string();
  let task_id = task.id.to_string();
  let args = EmailArgs::PublishDecided {
    name: Cow::Borrowed(&publisher.name),
    scope: Cow::Borrowed(&task.package_scope),
    package: Cow::Borrowed(&task.package_name),
    version: Cow::Borrowed(&version),
    approved,
    decided_by: (!approved).then_some(Cow::Borrowed(decided_by)),
    task_id: Cow::Borrowed(&task_id),
    registry_url: Cow::Borrowed(registry_url.as_str()),
    registry_name: Cow::Borrowed(&email_sender.from_name),
    support_email: Cow::Borrowed(&email_sender.from),
  };
  if let Err(err) =
    emails::enqueue(db, email_sender, email_queue, email, args, None).await
  {
    error!("failed to queue publish decision email: {:?}", err);
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use crate::api::ApiSource;
  use crate::api::ApiStagedSource;
  use crate::util::test::ApiResultExt;
  use crate::util::test::TestSetup;
  use hyper::StatusCode;
  use serde_json::json;
  use shared::db::CreatePublishingTaskResult;
  use shared::ids::PackageName;
  use shared::ids::Version;
  use shared::models::DependencyKind;
  use shared::models::ExportsMap;
  use shared::models::NewPublishingTask;
  use shared::models::NewScopeMember;
  use shared::models::PublishApprovalPolicy;
  use shared::models::PublishApprovers;
  use shared::models::PublishingTaskStatus;
  use shared::models::StagedDependency;
  use shared::models::StagedFile;
  use shared::models::StagedNpmTarball;
  use shared::models::StagedVersion;
  use shared::models::TokenType;
  use uuid::Uuid;

  use crate::api::ApiPublishApprovals;
  use crate::api::ApiPublishingTask;
  use crate::api::ApiPublishingTaskStatus;

  async fn setup(count: u32, approvers: PublishApprovers) -> TestSetup {
    let t = TestSetup::new().await;
    for (user, is_admin) in [(&t.user2, true), (&t.user3, true)] {
      t.db()
        .add_user_to_scope(NewScopeMember {
          scope: &t.scope.scope,
          user_id: user.user.id,
          is_admin,
        })
        .await
        .unwrap();
    }
    t.db()
      .scope_set_publish_approval(
        &t.user1.user.id,
        false,
        &t.scope.scope,
        Some(&PublishApprovalPolicy {
          count,
          approvers,
          exclude_author: true,
        }),
      )
      .await
      .unwrap();
    t
  }

  async fn staged_task(t: &TestSetup, version: &str) -> Uuid {
    let package = PackageName::try_from("foo").unwrap();
    let version = Version::try_from(version).unwrap();
    let _ = t
      .db()
      .create_package(&t.scope.scope, &package)
      .await
      .unwrap();
    let CreatePublishingTaskResult::Created((task, _)) = t
      .db()
      .create_publishing_task(NewPublishingTask {
        user_id: Some(t.user1.user.id),
        package_scope: &t.scope.scope,
        package_name: &package,
        package_version: &version,
        config_file: &"/jsr.json".try_into().unwrap(),
      })
      .await
      .unwrap()
    else {
      unreachable!()
    };
    t.db()
      .set_publishing_task_tarball_hash(task.id, "sha256-test")
      .await
      .unwrap();
    t.db()
      .update_publishing_task_status(
        None,
        task.id,
        PublishingTaskStatus::Pending,
        PublishingTaskStatus::Processing,
        None,
      )
      .await
      .unwrap();
    t.db()
      .stage_publishing_task(
        task.id,
        &StagedVersion {
          readme_path: None,
          exports: ExportsMap::mock(),
          uses_npm: true,
          meta: Default::default(),
          license: "MIT".to_string(),
          files: vec![StagedFile {
            path: "/mod.ts".try_into().unwrap(),
            size: 1,
            checksum: Some("sha256-a".to_string()),
          }],
          dependencies: vec![StagedDependency {
            kind: DependencyKind::Npm,
            name: "chalk".to_string(),
            constraint: "^5".to_string(),
            path: "".to_string(),
            fallback_url: None,
          }],
          npm_tarball: StagedNpmTarball {
            revision: 1,
            sha1: "a".to_string(),
            sha512: "b".to_string(),
            size: 1,
            bin: Default::default(),
          },
          rekor_log_id: None,
        },
      )
      .await
      .unwrap();
    task.id
  }

  async fn status(t: &TestSetup, id: Uuid) -> PublishingTaskStatus {
    t.db()
      .get_publishing_task(id)
      .await
      .unwrap()
      .unwrap()
      .0
      .status
  }

  #[tokio::test]
  async fn author_and_non_members_cannot_approve() {
    let mut t = setup(1, PublishApprovers::Admins).await;
    let id = staged_task(&t, "1.0.0").await;

    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "notPublishApprover")
      .await;

    let token = t.staff_user.token.clone();
    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&token))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "notPublishApprover")
      .await;

    assert_eq!(status(&t, id).await, PublishingTaskStatus::Staged);
  }

  #[tokio::test]
  async fn member_not_eligible_under_admin_policy() {
    let mut t = setup(1, PublishApprovers::Admins).await;
    t.db()
      .update_scope_member_role(
        &t.user1.user.id,
        false,
        &t.scope.scope,
        t.user3.user.id,
        false,
      )
      .await
      .unwrap();
    let id = staged_task(&t, "1.0.0").await;
    let token = t.user3.token.clone();
    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&token))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "notPublishApprover")
      .await;
  }

  #[tokio::test]
  async fn personal_access_token_cannot_approve() {
    let mut t = setup(1, PublishApprovers::Admins).await;
    let id = staged_task(&t, "1.0.0").await;
    let token = crate::token::create_token(
      &t.db(),
      t.user2.user.id,
      TokenType::Personal,
      None,
      None,
      None,
    )
    .await
    .unwrap();
    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&token))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::FORBIDDEN, "credentialNotInteractive")
      .await;
    assert_eq!(status(&t, id).await, PublishingTaskStatus::Staged);
  }

  #[tokio::test]
  async fn threshold_and_reject() {
    let mut t = setup(2, PublishApprovers::Admins).await;
    let id = staged_task(&t, "1.0.0").await;
    let user2 = t.user2.token.clone();
    let user3 = t.user3.token.clone();

    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&user2))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Staged);

    let mut resp = t
      .http()
      .get(format!("/api/publish_status/{id}/approval"))
      .token(Some(&user3))
      .call()
      .await
      .unwrap();
    let approvals: ApiPublishApprovals = resp.expect_ok().await;
    assert!(approvals.can_decide);
    assert!(approvals.can_discard);
    assert_eq!(approvals.decisions.len(), 1);
    assert!(approvals.decisions[0].eligible);
    assert_eq!(approvals.files.len(), 1);

    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&user3))
      .body_json(json!({ "decision": "reject" }))
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Rejected);

    let mut resp = t
      .http()
      .get(format!("/api/publish_status/{id}"))
      .header(
        hyper::header::HeaderName::from_static(super::CLIENT_FEATURES_HEADER),
        "staged-publishing".try_into().unwrap(),
      )
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Rejected);
    let error = task.error.unwrap();
    assert_eq!(error.code, "publishRejected");
    assert!(
      error.message.contains("rejected by User 3"),
      "{}",
      error.message
    );

    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&user3))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::CONFLICT, "publishNotStaged")
      .await;

    let id = staged_task(&t, "2.0.0").await;
    for token in [&user2, &user3] {
      let mut resp = t
        .http()
        .post(format!("/api/publish_status/{id}/approval"))
        .token(Some(token))
        .body_json(json!({ "decision": "approve" }))
        .call()
        .await
        .unwrap();
      let _: ApiPublishingTask = resp.expect_ok().await;
    }
    assert_ne!(status(&t, id).await, PublishingTaskStatus::Staged);
    assert!(
      t.db()
        .get_package_version(
          &t.scope.scope,
          &"foo".try_into().unwrap(),
          &"2.0.0".try_into().unwrap()
        )
        .await
        .unwrap()
        .is_some()
    );
  }

  #[tokio::test]
  async fn removed_approver_loses_vote() {
    let mut t = setup(2, PublishApprovers::Admins).await;
    let id = staged_task(&t, "1.0.0").await;
    let user2 = t.user2.token.clone();
    let user3 = t.user3.token.clone();

    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&user2))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    let _: ApiPublishingTask = resp.expect_ok().await;

    t.db()
      .delete_scope_member(&t.scope.scope, t.user2.user.id)
      .await
      .unwrap();

    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/approval"))
      .token(Some(&user3))
      .body_json(json!({ "decision": "approve" }))
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Staged);
  }

  #[tokio::test]
  async fn publisher_can_discard() {
    let mut t = setup(1, PublishApprovers::Admins).await;
    t.db()
      .update_scope_member_role(
        &t.user2.user.id,
        false,
        &t.scope.scope,
        t.user1.user.id,
        false,
      )
      .await
      .unwrap();
    let id = staged_task(&t, "1.0.0").await;
    let mut resp = t
      .http()
      .post(format!("/api/publish_status/{id}/discard"))
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Rejected);
  }

  #[tokio::test]
  async fn staged_source_lists_files() {
    let mut t = setup(1, PublishApprovers::Admins).await;
    let id = staged_task(&t, "1.0.0").await;

    let mut resp = t
      .http()
      .get(format!("/api/publishing_tasks/{id}/approval/source"))
      .call()
      .await
      .unwrap();
    let source: ApiStagedSource = resp.expect_ok().await;
    let ApiSource::Dir { entries } = source.source else {
      panic!("expected a directory listing");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "mod.ts");

    let mut resp = t
      .http()
      .get(format!(
        "/api/publishing_tasks/{id}/approval/source?path=/nope"
      ))
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::NOT_FOUND, "packagePathNotFound")
      .await;
  }

  #[tokio::test]
  async fn old_clients_see_awaiting_approval() {
    let mut t = setup(1, PublishApprovers::Admins).await;
    let id = staged_task(&t, "1.0.0").await;

    let mut resp = t
      .http()
      .get(format!("/api/publish_status/{id}"))
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Failure);
    let error = task.error.unwrap();
    assert_eq!(error.code, "awaitingApproval");
    assert!(error.message.contains(&format!("status/{id}")));

    let mut resp = t
      .http()
      .get(format!("/api/publish_status/{id}"))
      .header(
        hyper::header::HeaderName::from_static(super::CLIENT_FEATURES_HEADER),
        "staged-publishing".try_into().unwrap(),
      )
      .call()
      .await
      .unwrap();
    let task: ApiPublishingTask = resp.expect_ok().await;
    assert_eq!(task.status, ApiPublishingTaskStatus::Staged);
    assert!(task.error.is_none());
  }

  #[tokio::test]
  async fn publish_approval_settings() {
    let mut t = TestSetup::new().await;
    let mut resp = t
      .http()
      .patch("/api/scopes/scope")
      .body_json(
        json!({ "publishApproval": { "count": 0, "approvers": "admins" } }),
      )
      .call()
      .await
      .unwrap();
    resp
      .expect_err_code(StatusCode::BAD_REQUEST, "invalidPublishApprovalPolicy")
      .await;

    let mut resp = t
      .http()
      .patch("/api/scopes/scope")
      .body_json(
        json!({ "publishApproval": { "count": 1, "approvers": "members" } }),
      )
      .call()
      .await
      .unwrap();
    let scope: serde_json::Value = resp.expect_ok().await;
    assert_eq!(
      scope["publishApproval"],
      json!({ "count": 1, "approvers": "members", "excludeAuthor": true })
    );

    t.db()
      .create_package(&t.scope.scope, &"foo".try_into().unwrap())
      .await
      .unwrap();
    let mut resp = t
      .http()
      .patch("/api/scopes/scope/packages/foo")
      .body_json(json!({ "publishApproval": { "required": false } }))
      .call()
      .await
      .unwrap();
    let package: serde_json::Value = resp.expect_ok().await;
    assert_eq!(package["publishApproval"], json!({ "required": false }));
  }
}
