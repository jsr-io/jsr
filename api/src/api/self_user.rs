// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use crate::router::RequestExt;
use axum::Router;
use axum::body::Body;
use axum::routing::delete;
use axum::routing::get;
use axum::routing::patch;
use axum::routing::post;
use hyper::Request;
use hyper::Response;
use hyper::StatusCode;
use tracing::Span;
use tracing::field;
use tracing::instrument;

use std::borrow::Cow;

use uuid::Uuid;

use crate::RegistryUrl;
use crate::iam::ReqIamExt;
use crate::util;
use crate::util::ApiResult;
use crate::util::RequestIdExt;
use crate::util::decode_json;
use shared::db::Database;
use shared::db::UserDeleteResult;
use shared::emails;
use shared::emails::EmailArgs;
use shared::emails::EmailQueue;
use shared::emails::EmailSender;
use shared::models::PackagePublishPermission;
use shared::models::Permission;
use shared::models::TokenType;
use shared::models::UserPublic;

use super::ApiCreateTokenRequest;
use super::ApiCreatedToken;
use super::ApiError;
use super::ApiFullUser;
use super::ApiNotificationSettings;
use super::ApiScope;
use super::ApiScopeInvite;
use super::ApiScopeMember;
use super::ApiTicket;
use super::ApiToken;
use super::ApiUpdateNotificationSettingsRequest;

pub fn self_user_router() -> Router {
  Router::new()
    .route("/", get(util::auth(util::json(get_handler))))
    .route("/", delete(util::auth(delete_account)))
    .route("/scopes", get(util::auth(util::json(list_scopes_handler))))
    .route(
      "/member/{scope}",
      get(util::auth(util::json(get_member_handler))),
    )
    .route(
      "/invites",
      get(util::auth(util::json(list_invites_handler))),
    )
    .route(
      "/invites/{scope}",
      post(util::auth(util::json(accept_invite_handler))),
    )
    .route(
      "/invites/{scope}",
      delete(util::auth(decline_invite_handler)),
    )
    .route("/tokens", get(util::auth(util::json(list_tokens))))
    .route("/tokens", post(util::auth(util::json(create_token))))
    .route("/tokens/{id}", delete(util::auth(delete_token)))
    .route("/tickets", get(util::auth(util::json(list_tickets))))
    .route(
      "/notifications",
      get(util::auth(util::json(get_notifications_handler))),
    )
    .route(
      "/notifications",
      patch(util::auth(util::json(update_notifications_handler))),
    )
    .route(
      "/notifications/{scope}",
      patch(util::auth(util::json(update_scope_notifications_handler))),
    )
}

#[instrument(name = "GET /api/user", skip(req))]
pub async fn get_handler(req: Request<Body>) -> ApiResult<ApiFullUser> {
  let iam = req.iam();
  let current_user = iam.check_current_user_access()?.to_owned();
  Ok(current_user.into())
}

#[instrument(name = "DELETE /api/user", skip(req))]
async fn delete_account(req: Request<Body>) -> ApiResult<Response<Body>> {
  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  if current_user.id == Uuid::nil() {
    return Err(ApiError::CannotDeleteServiceAccount);
  }

  let db = req.data::<Database>().unwrap();
  let user_id = current_user.id;

  match db.delete_user(&user_id, false, user_id).await? {
    UserDeleteResult::Deleted => {}
    UserDeleteResult::NotFound => return Err(ApiError::UserNotFound),
    UserDeleteResult::Held => return Err(ApiError::UserDeletionHeld),
  }

  let resp = Response::builder()
    .status(StatusCode::NO_CONTENT)
    .body(Body::empty())
    .unwrap();
  Ok(resp)
}

#[instrument(name = "GET /api/user/scopes", skip(req))]
pub async fn list_scopes_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiScope>> {
  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();
  let scopes = db.get_member_scopes_by_user(&current_user.id).await?;

  Ok(scopes.into_iter().map(ApiScope::from).collect())
}

#[instrument(name = "GET /api/user/member/:scope", skip(req), fields(scope))]
pub async fn get_member_handler(
  req: Request<Body>,
) -> ApiResult<ApiScopeMember> {
  let scope = req.param_scope()?;
  Span::current().record("scope", field::display(&scope));

  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();

  let scope_member = db
    .get_scope_member(&scope, current_user.id)
    .await?
    .ok_or(ApiError::ScopeMemberNotFound)?;

  Ok((scope_member, UserPublic::from(current_user.clone())).into())
}

#[instrument(name = "GET /api/user/notifications", skip(req))]
pub async fn get_notifications_handler(
  req: Request<Body>,
) -> ApiResult<ApiNotificationSettings> {
  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();
  let settings = db
    .get_publish_notification_settings(current_user.id)
    .await?;

  Ok(settings.into())
}

#[instrument(name = "PATCH /api/user/notifications", skip(req))]
pub async fn update_notifications_handler(
  mut req: Request<Body>,
) -> ApiResult<ApiNotificationSettings> {
  let ApiUpdateNotificationSettingsRequest {
    publish_notifications,
  } = decode_json(&mut req).await?;

  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();
  db.set_publish_notifications(current_user.id, publish_notifications)
    .await?;
  let settings = db
    .get_publish_notification_settings(current_user.id)
    .await?;

  Ok(settings.into())
}

#[instrument(
  name = "PATCH /api/user/notifications/:scope",
  skip(req),
  fields(scope)
)]
pub async fn update_scope_notifications_handler(
  mut req: Request<Body>,
) -> ApiResult<ApiNotificationSettings> {
  let scope = req.param_scope()?;
  Span::current().record("scope", field::display(&scope));

  let ApiUpdateNotificationSettingsRequest {
    publish_notifications,
  } = decode_json(&mut req).await?;

  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();
  if !db
    .set_scope_publish_notifications(
      current_user.id,
      &scope,
      publish_notifications,
    )
    .await?
  {
    return Err(ApiError::ScopeMemberNotFound);
  }
  let settings = db
    .get_publish_notification_settings(current_user.id)
    .await?;

  Ok(settings.into())
}

#[instrument(name = "GET /api/user/invites", skip(req))]
pub async fn list_invites_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiScopeInvite>> {
  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();

  let scope_invites = db.get_scope_invites_by_user(&current_user.id).await?;

  let scope_invites = scope_invites
    .into_iter()
    .map(ApiScopeInvite::from)
    .collect();

  Ok(scope_invites)
}

#[instrument(name = "POST /api/user/invites/:scope", skip(req), fields(scope))]
pub async fn accept_invite_handler(
  req: Request<Body>,
) -> ApiResult<ApiScopeMember> {
  let scope = req.param_scope()?;
  Span::current().record("scope", field::display(&scope));

  let iam = req.iam();
  let current_user = iam.check_current_user_access()?.to_owned();

  let db = req.data::<Database>().unwrap();

  let member = db
    .accept_scope_invite(&current_user.id, &scope)
    .await?
    .ok_or(ApiError::ScopeInviteNotFound)?;

  Ok((member, UserPublic::from(current_user)).into())
}

#[instrument(
  name = "DELETE /api/user/invites/:scope",
  skip(req),
  fields(scope)
)]
pub async fn decline_invite_handler(
  req: Request<Body>,
) -> ApiResult<Response<Body>> {
  let scope = req.param_scope()?;
  Span::current().record("scope", field::display(&scope));

  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();

  db.delete_scope_invite(&current_user.id, false, &current_user.id, &scope)
    .await?;

  let resp = Response::builder()
    .status(StatusCode::NO_CONTENT)
    .body(Body::empty())
    .unwrap();
  Ok(resp)
}

#[instrument("GET /api/user/tokens")]
async fn list_tokens(req: Request<Body>) -> Result<Vec<ApiToken>, ApiError> {
  let iam = req.iam();
  let user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();

  let tokens = db.list_tokens(user.id).await?;

  Ok(tokens.into_iter().map(ApiToken::from).collect())
}

#[instrument("POST /api/user/tokens")]
async fn create_token(
  mut req: Request<Body>,
) -> Result<ApiCreatedToken, ApiError> {
  let ApiCreateTokenRequest {
    description,
    expires_at,
    permissions,
  } = decode_json(&mut req).await?;

  let description = description.trim().replace('\n', " ").replace('\r', "");
  if description.is_empty() {
    return Err(ApiError::MalformedRequest {
      msg: "description must not be empty".into(),
    });
  }
  if description.len() > 250 {
    return Err(ApiError::MalformedRequest {
      msg: "description must not be longer than 250 characters".into(),
    });
  }
  if description.contains(|c: char| c.is_control()) {
    return Err(ApiError::MalformedRequest {
      msg: "description must not contain control characters".into(),
    });
  }

  if let Some(permissions) = permissions.as_ref()
    && permissions.0.len() != 1
  {
    return Err(ApiError::MalformedRequest {
      msg: "permissions must contain exactly one element".into(),
    });
  }

  let iam = req.iam();
  let user = iam.check_authorization_approve_access()?;

  let db = req.data::<Database>().unwrap();

  let secret = crate::token::create_token(
    db,
    user.id,
    TokenType::Personal,
    Some(description),
    expires_at,
    permissions,
  )
  .await?;

  let hash = crate::token::hash(&secret);
  let token = db.get_token_by_hash(&hash).await?.unwrap();

  if let Some(ref email) = user.email {
    let email_sender = req.data::<Option<EmailSender>>().unwrap();
    let registry_url = req.data::<RegistryUrl>().unwrap();
    if let Some(email_sender) = email_sender {
      let permissions = if let Some(permissions) = &token.permissions {
        match &permissions.0[0] {
          Permission::PackagePublish(PackagePublishPermission::Scope {
            scope,
          }) => Cow::Owned(format!(
            "Publish new versions to any package in the @{} scope",
            scope
          )),
          Permission::PackagePublish(PackagePublishPermission::Package {
            scope,
            package,
          }) => Cow::Owned(format!(
            "Publish new versions of the @{}/{} package",
            scope, package
          )),
          Permission::PackagePublish(PackagePublishPermission::Version {
            scope,
            package,
            version,
            ..
          }) => Cow::Owned(format!(
            "Publish the {} version of the @{}/{} package",
            version, scope, package
          )),
        }
      } else {
        Cow::Borrowed("Full account access")
      };

      let expiry = token
        .expires_at
        .map(|e| Cow::Owned(e.to_string()))
        .unwrap_or_else(|| Cow::Borrowed("never"));

      let email_args = EmailArgs::PersonalAccessToken {
        token_description: Cow::Borrowed(token.description.as_ref().unwrap()),
        token_permissions: permissions,
        token_expiry: expiry,
        name: Cow::Borrowed(&user.name),
        registry_url: Cow::Borrowed(registry_url.0.as_str()),
        registry_name: Cow::Borrowed(&email_sender.from_name),
        support_email: Cow::Borrowed(&email_sender.from),
      };
      if let Err(err) = emails::enqueue(
        db,
        email_sender,
        req.data::<EmailQueue>().unwrap(),
        email.clone(),
        email_args,
        None,
      )
      .await
      {
        tracing::error!("failed to queue email: {:?}", err);
      }
    }
  }

  Ok(ApiCreatedToken {
    token: token.into(),
    secret,
  })
}

#[instrument("DELETE /api/user/tokens/:id")]
async fn delete_token(req: Request<Body>) -> Result<Response<Body>, ApiError> {
  let id = req.param_uuid("id")?;

  let iam = req.iam();
  let user = iam.check_authorization_approve_access()?;

  let db = req.data::<Database>().unwrap();

  if !db.delete_token(user.id, id).await? {
    return Err(ApiError::TokenNotFound);
  };

  let resp = Response::builder()
    .status(hyper::StatusCode::NO_CONTENT)
    .body(Body::empty())
    .unwrap();
  Ok(resp)
}

#[instrument(name = "GET /api/user/tickets", skip(req))]
pub async fn list_tickets(req: Request<Body>) -> ApiResult<Vec<ApiTicket>> {
  let iam = req.iam();
  let current_user = iam.check_current_user_access()?;

  let db = req.data::<Database>().unwrap();

  let tickets = db.list_tickets_for_user(current_user.id).await?;
  // Somebody's own tickets, read as themselves: staff notes are withheld even
  // if the reader happens to be staff, because this is the account view rather
  // than the admin one.
  Ok(
    tickets
      .into_iter()
      .map(|ticket| ApiTicket::for_viewer(ticket, false))
      .collect(),
  )
}

#[cfg(test)]
mod tests {
  use hyper::StatusCode;
  use serde_json::json;

  use crate::api::ApiCreatedToken;
  use crate::api::ApiFullUser;
  use crate::api::ApiNotificationSettings;
  use crate::api::ApiToken;
  use crate::api::ApiTokenType;
  use crate::util::test::ApiResultExt;
  use crate::util::test::TestSetup;

  #[tokio::test]
  async fn list_tokens() {
    let mut t = TestSetup::new().await;

    let tokens: Vec<ApiToken> = t
      .http()
      .get("/api/user/tokens")
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;

    assert_eq!(tokens.len(), 1);
    assert!(
      matches!(tokens[0].r#type, ApiTokenType::Web),
      "{:?}",
      tokens[0].r#type
    );
  }

  #[tokio::test]
  async fn create_and_delete_token() {
    let mut t = TestSetup::new().await;

    let token: ApiCreatedToken = t
      .http()
      .post("/api/user/tokens")
      .body_json(json!({
        "description": "test token",
        "expires_at": null,
        "permissions": null
      }))
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;

    let secret = token.secret;

    let user: ApiFullUser = t
      .http()
      .get("/api/user")
      .token(Some(&secret))
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert_eq!(user.id, t.user1.user.id);

    let token = token.token;
    assert_eq!(token.description.unwrap(), "test token");
    assert!(
      matches!(token.r#type, ApiTokenType::Personal),
      "{:?}",
      token.r#type
    );

    let tokens: Vec<ApiToken> = t
      .http()
      .get("/api/user/tokens")
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert_eq!(tokens.len(), 2);
    assert!(
      matches!(tokens[0].r#type, ApiTokenType::Personal),
      "{:?}",
      tokens[1].r#type
    );
    assert!(
      matches!(tokens[1].r#type, ApiTokenType::Web),
      "{:?}",
      tokens[0].r#type
    );

    // can't create another token with this token
    t.http()
      .post("/api/user/tokens")
      .token(Some(&secret))
      .body_json(json!({
        "description": "test token",
        "expires_at": null,
        "permissions": null
      }))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::FORBIDDEN, "credentialNotInteractive")
      .await;

    t.http()
      .delete(format!("/api/user/tokens/{}", token.id))
      .call()
      .await
      .unwrap()
      .expect_ok_no_content()
      .await;

    let tokens: Vec<ApiToken> = t
      .http()
      .get("/api/user/tokens")
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;

    assert_eq!(tokens.len(), 1);
    assert!(
      matches!(tokens[0].r#type, ApiTokenType::Web),
      "{:?}",
      tokens[0].r#type
    );

    // can't delete the token again
    t.http()
      .delete(format!("/api/user/tokens/{}", token.id))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "tokenNotFound")
      .await;

    // can't use the token anymore
    t.http()
      .get("/api/user")
      .token(Some(&secret))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::UNAUTHORIZED, "invalidBearerToken")
      .await;
  }

  #[tokio::test]
  async fn delete_own_account() {
    let mut t = TestSetup::new().await;

    let user2_id = t.user2.user.id;
    let user2_token = t.user2.token.clone();

    // Create a scope owned solely by user2
    let scope_name = "user2scope";
    t.http()
      .post("/api/scopes")
      .body_json(json!({ "scope": scope_name, "description": "" }))
      .token(Some(&user2_token))
      .call()
      .await
      .unwrap()
      .expect_ok::<crate::api::ApiScope>()
      .await;

    // Delete user2's account
    t.http()
      .delete("/api/user")
      .token(Some(&user2_token))
      .call()
      .await
      .unwrap()
      .expect_ok_no_content()
      .await;

    // User2 no longer exists
    t.http()
      .get("/api/user")
      .token(Some(&user2_token))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::UNAUTHORIZED, "invalidBearerToken")
      .await;

    // user2's orphaned scope is now owned by the service account
    let members: Vec<crate::api::ApiScopeMember> = t
      .http()
      .get(format!("/api/scopes/{scope_name}/members"))
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].user.id, uuid::Uuid::nil());
    assert!(members[0].is_admin);

    // The deletion audit entry retains an identity tombstone for forensics.
    let find_tombstone = || async {
      let (_, logs) = t
        .db()
        .list_audit_logs(0, 100, Some("user_delete"), None, false)
        .await
        .unwrap();
      logs
        .into_iter()
        .map(|(log, _)| log)
        .find(|log| log.action == "user_delete")
        .unwrap()
    };
    let tombstone = find_tombstone().await;
    assert_eq!(tombstone.meta["name"], "User 2");
    assert_eq!(tombstone.meta["github_id"], 102);

    // Tombstones younger than the cutoff are left alone.
    let anonymized = t
      .db()
      .anonymize_deleted_users(chrono::Utc::now() - chrono::Duration::days(1))
      .await
      .unwrap();
    assert_eq!(anonymized, 0);

    // Once past the cutoff, name and email are stripped but the
    // pseudonymous identifiers remain.
    let anonymized = t
      .db()
      .anonymize_deleted_users(chrono::Utc::now() + chrono::Duration::days(1))
      .await
      .unwrap();
    assert_eq!(anonymized, 1);
    let tombstone = find_tombstone().await;
    assert!(tombstone.meta.get("name").is_none());
    assert!(tombstone.meta.get("email").is_none());
    assert_eq!(tombstone.meta["github_id"], 102);
    assert_eq!(
      tombstone.meta["user_id"],
      serde_json::Value::String(user2_id.to_string())
    );
  }

  #[tokio::test]
  async fn deletion_hold_blocks_account_deletion() {
    let mut t = TestSetup::new().await;

    let user2_id = t.user2.user.id;
    let user2_token = t.user2.token.clone();
    let staff_token = t.staff_user.token.clone();

    // Staff places a deletion hold on user2
    let user: crate::api::ApiFullUser = t
      .http()
      .patch(format!("/api/admin/users/{}", user2_id))
      .body_json(json!({ "deletionHold": true }))
      .token(Some(&staff_token))
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert!(user.deletion_hold);

    // Self-service deletion is blocked
    t.http()
      .delete("/api/user")
      .token(Some(&user2_token))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::CONFLICT, "userDeletionHeld")
      .await;

    // Admin deletion is blocked too
    t.http()
      .delete(format!("/api/admin/users/{}", user2_id))
      .token(Some(&staff_token))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::CONFLICT, "userDeletionHeld")
      .await;

    // Lifting the hold allows deletion again
    t.http()
      .patch(format!("/api/admin/users/{}", user2_id))
      .body_json(json!({ "deletionHold": false }))
      .token(Some(&staff_token))
      .call()
      .await
      .unwrap()
      .expect_ok::<crate::api::ApiFullUser>()
      .await;

    t.http()
      .delete("/api/user")
      .token(Some(&user2_token))
      .call()
      .await
      .unwrap()
      .expect_ok_no_content()
      .await;
  }

  #[tokio::test]
  async fn notification_settings() {
    let mut t = TestSetup::new().await;
    let scope = t.scope.scope.to_string();

    let settings: ApiNotificationSettings = t
      .http()
      .get("/api/user/notifications")
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert!(settings.publish_notifications);
    assert_eq!(settings.scopes.len(), 1);
    assert_eq!(settings.scopes[0].scope.to_string(), scope);
    assert!(settings.scopes[0].publish_notifications);

    let settings: ApiNotificationSettings = t
      .http()
      .patch(format!("/api/user/notifications/{scope}"))
      .body_json(json!({ "publishNotifications": false }))
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert!(settings.publish_notifications);
    assert!(!settings.scopes[0].publish_notifications);

    let settings: ApiNotificationSettings = t
      .http()
      .patch("/api/user/notifications")
      .body_json(json!({ "publishNotifications": false }))
      .call()
      .await
      .unwrap()
      .expect_ok()
      .await;
    assert!(!settings.publish_notifications);

    t.http()
      .patch("/api/user/notifications/notmember")
      .body_json(json!({ "publishNotifications": false }))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "scopeMemberNotFound")
      .await;
  }
}
