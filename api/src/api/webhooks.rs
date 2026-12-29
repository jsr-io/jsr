// Copyright 2024 the JSR authors. All rights reserved. MIT license.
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
use uuid::Uuid;

use super::errors::ApiError;
use super::types::*;
use crate::iam::IamHandler;
use crate::iam::ReqIamExt;
use crate::router::RequestExt;
use crate::util;
use crate::util::ApiResult;
use crate::util::RequestIdExt;
use crate::util::decode_json;
use shared::db::Database;
use shared::ids::PackageName;
use shared::ids::ScopeName;
use shared::ids::Version;
use shared::models::NewWebhookEndpoint;
use shared::models::UpdateWebhookEndpoint;
use shared::models::WebhookEndpoint;
use shared::models::WebhookEventKind;
use shared::models::WebhookPayload;
use shared::webhooks::Webhooks;

const MAX_SECRET_LENGTH: usize = 256;

pub fn webhook_router() -> Router {
  Router::new()
    .route("/", get(util::auth(util::json(list_handler))))
    .route("/", post(util::auth(util::json(create_handler))))
    .route("/{webhook}", get(util::auth(util::json(get_handler))))
    .route("/{webhook}", patch(util::auth(util::json(update_handler))))
    .route("/{webhook}", delete(util::auth(delete_handler)))
    .route(
      "/{webhook}/test",
      post(util::auth(util::json(test_handler))),
    )
    .route(
      "/{webhook}/deliveries",
      get(util::auth(util::json(list_deliveries_handler))),
    )
    .route(
      "/{webhook}/deliveries/{delivery}",
      get(util::auth(util::json(get_delivery_handler))),
    )
    .route(
      "/{webhook}/deliveries/{delivery}/redeliver",
      post(util::auth(util::json(redeliver_handler))),
    )
}

struct Ctx<'a> {
  iam: IamHandler<'a>,
  db: &'a Database,
  webhooks: &'a Webhooks,
  scope: ScopeName,
  package: Option<PackageName>,
}

impl<'a> Ctx<'a> {
  fn new(req: &'a Request<Body>) -> Result<Self, ApiError> {
    let scope = req.param_scope()?;
    Span::current().record("scope", field::display(&scope));
    let package = match req.param("package") {
      Some(_) => Some(req.param_package()?),
      None => None,
    };
    Ok(Self {
      iam: req.iam(),
      db: req.data::<Database>().unwrap(),
      webhooks: req.data::<Webhooks>().unwrap(),
      scope,
      package,
    })
  }

  async fn endpoint(&self, id: Uuid) -> ApiResult<WebhookEndpoint> {
    self.iam.check_scope_admin_access(&self.scope).await?;
    self
      .db
      .get_webhook_endpoint(&self.scope, self.package.as_ref(), id)
      .await?
      .ok_or(ApiError::WebhookNotFound)
  }

  async fn send(
    &self,
    webhook_id: Uuid,
    delivery_id: Uuid,
  ) -> ApiResult<ApiWebhookDelivery> {
    self.webhooks.enqueue(self.db, vec![delivery_id]).await;
    let delivery = self
      .db
      .get_webhook_delivery(webhook_id, delivery_id)
      .await?
      .ok_or(ApiError::WebhookDeliveryNotFound)?;
    Ok(delivery.into())
  }
}

fn validate_events(
  package: Option<&PackageName>,
  events: &[WebhookEventKind],
) -> Result<(), ApiError> {
  if events.is_empty() {
    return Err(ApiError::MalformedRequest {
      msg: "events must not be empty".into(),
    });
  }
  if package.is_some() && !events.iter().all(|e| e.is_package_event()) {
    return Err(ApiError::MalformedRequest {
      msg: "package webhooks can only subscribe to package events".into(),
    });
  }
  Ok(())
}

fn validate_url(url: &str) -> Result<(), ApiError> {
  shared::webhooks::validate_url(url)
    .map(|_| ())
    .map_err(|msg| ApiError::MalformedRequest { msg: msg.into() })
}

fn validate_secret(secret: &str) -> Result<(), ApiError> {
  if secret.is_empty() || secret.len() > MAX_SECRET_LENGTH {
    return Err(ApiError::MalformedRequest {
      msg: format!("secret must be between 1 and {MAX_SECRET_LENGTH} bytes")
        .into(),
    });
  }
  Ok(())
}

#[instrument(
  name = "GET /api/scopes/:scope/webhooks",
  skip(req),
  err,
  fields(scope)
)]
async fn list_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiWebhookEndpoint>> {
  let ctx = Ctx::new(&req)?;
  ctx.iam.check_scope_admin_access(&ctx.scope).await?;
  let webhooks = ctx
    .db
    .list_webhook_endpoints(&ctx.scope, ctx.package.as_ref())
    .await?;
  Ok(webhooks.into_iter().map(Into::into).collect())
}

#[instrument(
  name = "POST /api/scopes/:scope/webhooks",
  skip(req),
  err,
  fields(scope)
)]
async fn create_handler(
  mut req: Request<Body>,
) -> ApiResult<ApiWebhookEndpoint> {
  let ApiCreateWebhookEndpointRequest {
    url,
    description,
    secret,
    events,
    payload_format,
    is_active,
  } = decode_json(&mut req).await?;
  let ctx = Ctx::new(&req)?;
  validate_events(ctx.package.as_ref(), &events)?;
  validate_url(&url)?;
  if let Some(secret) = &secret {
    validate_secret(secret)?;
  }

  let (user, sudo) = ctx.iam.check_scope_admin_access(&ctx.scope).await?;
  let secret = secret.map(|s| ctx.webhooks.key().encrypt(&s));

  let webhook = ctx
    .db
    .create_webhook_endpoint(
      &user.id,
      sudo,
      NewWebhookEndpoint {
        scope: &ctx.scope,
        package: ctx.package.as_ref(),
        url: &url,
        description: &description,
        secret: secret.as_deref(),
        events,
        payload_format,
        is_active,
      },
    )
    .await
    .map_err(|err| {
      if !err.is_foreign_key_violation() {
        err.into()
      } else if ctx.package.is_some() {
        ApiError::PackageNotFound
      } else {
        ApiError::ScopeNotFound
      }
    })?;

  Ok(webhook.into())
}

#[instrument(
  name = "GET /api/scopes/:scope/webhooks/:webhook",
  skip(req),
  err,
  fields(scope)
)]
async fn get_handler(req: Request<Body>) -> ApiResult<ApiWebhookEndpoint> {
  let ctx = Ctx::new(&req)?;
  let webhook = ctx.endpoint(req.param_uuid("webhook")?).await?;
  Ok(webhook.into())
}

#[instrument(
  name = "PATCH /api/scopes/:scope/webhooks/:webhook",
  skip(req),
  err,
  fields(scope)
)]
async fn update_handler(
  mut req: Request<Body>,
) -> ApiResult<ApiWebhookEndpoint> {
  let ApiUpdateWebhookEndpointRequest {
    url,
    description,
    secret,
    clear_secret,
    events,
    payload_format,
    is_active,
  } = decode_json(&mut req).await?;
  let ctx = Ctx::new(&req)?;
  let webhook_id = req.param_uuid("webhook")?;
  if let Some(events) = &events {
    validate_events(ctx.package.as_ref(), events)?;
  }
  if let Some(url) = &url {
    validate_url(url)?;
  }
  if let Some(secret) = &secret {
    validate_secret(secret)?;
  }

  let (user, sudo) = ctx.iam.check_scope_admin_access(&ctx.scope).await?;
  let secret = secret.map(|s| ctx.webhooks.key().encrypt(&s));

  let webhook = ctx
    .db
    .update_webhook_endpoint(
      &user.id,
      sudo,
      &ctx.scope,
      ctx.package.as_ref(),
      webhook_id,
      UpdateWebhookEndpoint {
        url,
        description,
        secret,
        clear_secret,
        events,
        payload_format,
        is_active,
      },
    )
    .await?
    .ok_or(ApiError::WebhookNotFound)?;

  Ok(webhook.into())
}

#[instrument(
  name = "DELETE /api/scopes/:scope/webhooks/:webhook",
  skip(req),
  err,
  fields(scope)
)]
async fn delete_handler(req: Request<Body>) -> ApiResult<Response<Body>> {
  let ctx = Ctx::new(&req)?;
  let webhook_id = req.param_uuid("webhook")?;

  let (user, sudo) = ctx.iam.check_scope_admin_access(&ctx.scope).await?;
  let deleted = ctx
    .db
    .delete_webhook_endpoint(
      &user.id,
      sudo,
      &ctx.scope,
      ctx.package.as_ref(),
      webhook_id,
    )
    .await?;
  if !deleted {
    return Err(ApiError::WebhookNotFound);
  }

  Ok(
    Response::builder()
      .status(StatusCode::NO_CONTENT)
      .body(Body::empty())
      .unwrap(),
  )
}

#[instrument(
  name = "GET /api/scopes/:scope/webhooks/:webhook/deliveries",
  skip(req),
  err,
  fields(scope)
)]
async fn list_deliveries_handler(
  req: Request<Body>,
) -> ApiResult<Vec<ApiWebhookDeliverySummary>> {
  let ctx = Ctx::new(&req)?;
  let webhook = ctx.endpoint(req.param_uuid("webhook")?).await?;
  let deliveries = ctx.db.list_webhook_deliveries(webhook.id).await?;
  Ok(deliveries.into_iter().map(Into::into).collect())
}

#[instrument(
  name = "GET /api/scopes/:scope/webhooks/:webhook/deliveries/:delivery",
  skip(req),
  err,
  fields(scope)
)]
async fn get_delivery_handler(
  req: Request<Body>,
) -> ApiResult<ApiWebhookDelivery> {
  let ctx = Ctx::new(&req)?;
  let delivery_id = req.param_uuid("delivery")?;
  let webhook = ctx.endpoint(req.param_uuid("webhook")?).await?;
  let delivery = ctx
    .db
    .get_webhook_delivery(webhook.id, delivery_id)
    .await?
    .ok_or(ApiError::WebhookDeliveryNotFound)?;
  Ok(delivery.into())
}

#[instrument(
  name = "POST /api/scopes/:scope/webhooks/:webhook/test",
  skip(req),
  err,
  fields(scope)
)]
async fn test_handler(req: Request<Body>) -> ApiResult<ApiWebhookDelivery> {
  let ctx = Ctx::new(&req)?;
  let webhook = ctx.endpoint(req.param_uuid("webhook")?).await?;
  let payload =
    sample_payload(webhook.events[0], &ctx.scope, ctx.package.as_ref());
  let delivery_id = ctx
    .db
    .create_webhook_test_delivery(&webhook, &payload)
    .await?;
  ctx.send(webhook.id, delivery_id).await
}

#[instrument(
  name = "POST /api/scopes/:scope/webhooks/:webhook/deliveries/:delivery/redeliver",
  skip(req),
  err,
  fields(scope)
)]
async fn redeliver_handler(
  req: Request<Body>,
) -> ApiResult<ApiWebhookDelivery> {
  let ctx = Ctx::new(&req)?;
  let delivery_id = req.param_uuid("delivery")?;
  let webhook = ctx.endpoint(req.param_uuid("webhook")?).await?;
  let new_delivery_id = ctx
    .db
    .redeliver_webhook(webhook.id, delivery_id)
    .await?
    .ok_or(ApiError::WebhookDeliveryNotFound)?;
  ctx.send(webhook.id, new_delivery_id).await
}

fn sample_payload(
  kind: WebhookEventKind,
  scope: &ScopeName,
  package: Option<&PackageName>,
) -> WebhookPayload {
  let scope = scope.clone();
  let package = package
    .cloned()
    .unwrap_or_else(|| PackageName::try_from("example").unwrap());
  let version = Version::new("0.0.0-test").unwrap();
  let user_id = Uuid::nil();
  match kind {
    WebhookEventKind::PackageVersionNpmTarballReady => {
      WebhookPayload::PackageVersionNpmTarballReady {
        scope,
        package,
        version,
      }
    }
    WebhookEventKind::PackageVersionPublished => {
      WebhookPayload::PackageVersionPublished {
        scope,
        package,
        version,
        user_id: None,
      }
    }
    WebhookEventKind::PackageVersionYanked => {
      WebhookPayload::PackageVersionYanked {
        scope,
        package,
        version,
        yanked: true,
      }
    }
    WebhookEventKind::PackageVersionDeleted => {
      WebhookPayload::PackageVersionDeleted {
        scope,
        package,
        version,
      }
    }
    WebhookEventKind::ScopePackageCreated => {
      WebhookPayload::ScopePackageCreated { scope, package }
    }
    WebhookEventKind::ScopePackageDeleted => {
      WebhookPayload::ScopePackageDeleted { scope, package }
    }
    WebhookEventKind::ScopePackageArchived => {
      WebhookPayload::ScopePackageArchived {
        scope,
        package,
        archived: true,
      }
    }
    WebhookEventKind::ScopeMemberAdded => {
      WebhookPayload::ScopeMemberAdded { scope, user_id }
    }
    WebhookEventKind::ScopeMemberRemoved => {
      WebhookPayload::ScopeMemberRemoved { scope, user_id }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::util::test::ApiResultExt;
  use crate::util::test::TestSetup;
  use serde_json::json;
  use shared::db::CreatePackageResult;
  use shared::models::WebhookPayloadFormat;

  fn body(events: serde_json::Value) -> serde_json::Value {
    json!({
      "url": "https://example.com/webhook",
      "description": "Test webhook",
      "secret": "my-secret-key",
      "events": events,
      "payloadFormat": "json",
      "isActive": true
    })
  }

  #[tokio::test]
  async fn webhook_crud() {
    let mut t = TestSetup::new().await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope/webhooks")
      .body_json(body(json!([
        "package_version_published",
        "scope_member_added"
      ])))
      .call()
      .await
      .unwrap();
    let webhook: ApiWebhookEndpoint = resp.expect_ok().await;
    assert_eq!(webhook.url, "https://example.com/webhook");
    assert_eq!(webhook.description, "Test webhook");
    assert_eq!(webhook.package, None);
    assert!(webhook.has_secret);
    assert!(webhook.is_active);
    assert_eq!(webhook.events.len(), 2);
    let id = webhook.id;

    let stored = t
      .db()
      .get_webhook_endpoint(&t.scope.scope, None, id)
      .await
      .unwrap()
      .unwrap();
    let secret = stored.secret.unwrap();
    assert_ne!(secret, "my-secret-key");
    assert_eq!(
      t.webhooks().key().decrypt(&secret).unwrap(),
      "my-secret-key"
    );

    let mut resp = t
      .http()
      .get(format!("/api/scopes/scope/webhooks/{id}"))
      .call()
      .await
      .unwrap();
    let webhook: ApiWebhookEndpoint = resp.expect_ok().await;
    assert_eq!(webhook.id, id);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/webhooks")
      .call()
      .await
      .unwrap();
    let webhooks: Vec<ApiWebhookEndpoint> = resp.expect_ok().await;
    assert_eq!(webhooks.len(), 1);

    let mut resp = t
      .http()
      .patch(format!("/api/scopes/scope/webhooks/{id}"))
      .body_json(json!({
        "url": "https://example.com/webhook-updated",
        "isActive": false,
        "payloadFormat": "discord"
      }))
      .call()
      .await
      .unwrap();
    let webhook: ApiWebhookEndpoint = resp.expect_ok().await;
    assert_eq!(webhook.url, "https://example.com/webhook-updated");
    assert_eq!(webhook.payload_format, WebhookPayloadFormat::Discord);
    assert!(!webhook.is_active);
    assert!(webhook.has_secret);

    let mut resp = t
      .http()
      .get(format!("/api/scopes/scope/webhooks/{id}/deliveries"))
      .call()
      .await
      .unwrap();
    let deliveries: Vec<ApiWebhookDeliverySummary> = resp.expect_ok().await;
    assert!(deliveries.is_empty());

    t.http()
      .get(format!(
        "/api/scopes/scope/webhooks/{id}/deliveries/{}",
        Uuid::new_v4()
      ))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "webhookDeliveryNotFound")
      .await;

    t.http()
      .delete(format!("/api/scopes/scope/webhooks/{id}"))
      .call()
      .await
      .unwrap()
      .expect_ok_no_content()
      .await;

    t.http()
      .get(format!("/api/scopes/scope/webhooks/{id}"))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "webhookNotFound")
      .await;

    t.http()
      .delete(format!("/api/scopes/scope/webhooks/{id}"))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "webhookNotFound")
      .await;
  }

  #[tokio::test]
  async fn webhook_validation() {
    let mut t = TestSetup::new().await;

    for request in [
      body(json!([])),
      json!({
        "url": "http://example.com/webhook",
        "events": ["scope_member_added"],
        "payloadFormat": "json",
        "isActive": true
      }),
      json!({
        "url": "https://127.0.0.1/webhook",
        "events": ["scope_member_added"],
        "payloadFormat": "json",
        "isActive": true
      }),
      json!({
        "url": "https://example.com/webhook",
        "secret": "",
        "events": ["scope_member_added"],
        "payloadFormat": "json",
        "isActive": true
      }),
      json!({
        "url": "https://example.com/webhook",
        "secret": "a".repeat(257),
        "events": ["scope_member_added"],
        "payloadFormat": "json",
        "isActive": true
      }),
    ] {
      t.http()
        .post("/api/scopes/scope/webhooks")
        .body_json(request)
        .call()
        .await
        .unwrap()
        .expect_err(StatusCode::BAD_REQUEST)
        .await;
    }

    let mut resp = t
      .http()
      .post("/api/scopes/scope/webhooks")
      .body_json(body(json!(["scope_member_added"])))
      .call()
      .await
      .unwrap();
    let webhook: ApiWebhookEndpoint = resp.expect_ok().await;

    t.http()
      .patch(format!("/api/scopes/scope/webhooks/{}", webhook.id))
      .body_json(json!({ "events": [] }))
      .call()
      .await
      .unwrap()
      .expect_err(StatusCode::BAD_REQUEST)
      .await;
  }

  #[tokio::test]
  async fn webhook_auth_required() {
    let mut t = TestSetup::new().await;

    t.unauthed_http()
      .get("/api/scopes/scope/webhooks")
      .call()
      .await
      .unwrap()
      .expect_err(StatusCode::UNAUTHORIZED)
      .await;

    t.unauthed_http()
      .post("/api/scopes/scope/webhooks")
      .body_json(body(json!(["scope_member_added"])))
      .call()
      .await
      .unwrap()
      .expect_err(StatusCode::UNAUTHORIZED)
      .await;

    let token = t.user2.token.clone();
    t.http()
      .get("/api/scopes/scope/webhooks")
      .token(Some(&token))
      .call()
      .await
      .unwrap()
      .expect_err(StatusCode::FORBIDDEN)
      .await;
  }

  #[tokio::test]
  async fn package_webhooks() {
    let mut t = TestSetup::new().await;
    let name = PackageName::try_from("foo").unwrap();
    let res = t.db().create_package(&t.scope.scope, &name).await.unwrap();
    assert!(matches!(res, CreatePackageResult::Ok { .. }));

    t.http()
      .post("/api/scopes/scope/packages/foo/webhooks")
      .body_json(body(json!(["scope_member_added"])))
      .call()
      .await
      .unwrap()
      .expect_err(StatusCode::BAD_REQUEST)
      .await;

    t.http()
      .post("/api/scopes/scope/packages/bar/webhooks")
      .body_json(body(json!(["package_version_yanked"])))
      .call()
      .await
      .unwrap()
      .expect_err(StatusCode::NOT_FOUND)
      .await;

    let mut resp = t
      .http()
      .post("/api/scopes/scope/packages/foo/webhooks")
      .body_json(body(json!(["package_version_yanked"])))
      .call()
      .await
      .unwrap();
    let webhook: ApiWebhookEndpoint = resp.expect_ok().await;
    assert_eq!(webhook.package.as_ref(), Some(&name));

    let mut resp = t
      .http()
      .get("/api/scopes/scope/packages/foo/webhooks")
      .call()
      .await
      .unwrap();
    let webhooks: Vec<ApiWebhookEndpoint> = resp.expect_ok().await;
    assert_eq!(webhooks.len(), 1);

    let mut resp = t
      .http()
      .get("/api/scopes/scope/webhooks")
      .call()
      .await
      .unwrap();
    let webhooks: Vec<ApiWebhookEndpoint> = resp.expect_ok().await;
    assert!(webhooks.is_empty());

    t.http()
      .get(format!("/api/scopes/scope/webhooks/{}", webhook.id))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "webhookNotFound")
      .await;

    t.http()
      .delete(format!("/api/scopes/scope/webhooks/{}", webhook.id))
      .call()
      .await
      .unwrap()
      .expect_err_code(StatusCode::NOT_FOUND, "webhookNotFound")
      .await;

    t.http()
      .delete("/api/scopes/scope/packages/foo")
      .call()
      .await
      .unwrap()
      .expect_ok_no_content()
      .await;
    assert!(
      t.db()
        .list_webhook_endpoints(&t.scope.scope, Some(&name))
        .await
        .unwrap()
        .is_empty()
    );
  }
}
