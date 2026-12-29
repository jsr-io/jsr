// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use base64::Engine;
use futures::future::join_all;
use ring::aead;
use ring::hmac;
use ring::rand::SecureRandom;
use ring::rand::SystemRandom;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use tracing::instrument;
use url::Url;
use uuid::Uuid;

use crate::db::Database;
use crate::models::WebhookDeliveryResult;
use crate::models::WebhookDeliveryStatus;
use crate::models::WebhookPayload;
use crate::models::WebhookPayloadFormat;
use crate::queue::Queue;
use crate::util::USER_AGENT;

pub const MAX_WEBHOOK_ATTEMPTS: i32 = 4;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BODY: usize = 64 * 1024;
const NONCE_LEN: usize = 12;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDispatchTask {
  pub id: Uuid,
}

#[derive(Clone)]
pub struct WebhookSecretKey(aead::LessSafeKey);

impl WebhookSecretKey {
  pub fn from_base64(encoded: &str) -> Result<Self, anyhow::Error> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &bytes)
      .map_err(|_| anyhow::anyhow!("the key must be 32 bytes"))?;
    Ok(Self(aead::LessSafeKey::new(key)))
  }

  pub fn encrypt(&self, plaintext: &str) -> String {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).unwrap();
    let mut in_out = plaintext.as_bytes().to_vec();
    self
      .0
      .seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::empty(),
        &mut in_out,
      )
      .unwrap();
    let mut out = nonce.to_vec();
    out.extend_from_slice(&in_out);
    base64::engine::general_purpose::STANDARD.encode(out)
  }

  pub fn decrypt(&self, stored: &str) -> Result<String, anyhow::Error> {
    let data = base64::engine::general_purpose::STANDARD.decode(stored)?;
    if data.len() < NONCE_LEN {
      anyhow::bail!("encrypted secret is too short");
    }
    let (nonce, ciphertext) = data.split_at(NONCE_LEN);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce)
      .map_err(|_| anyhow::anyhow!("invalid nonce"))?;
    let mut in_out = ciphertext.to_vec();
    let plaintext = self
      .0
      .open_in_place(nonce, aead::Aad::empty(), &mut in_out)
      .map_err(|_| anyhow::anyhow!("could not decrypt the webhook secret"))?;
    Ok(String::from_utf8(plaintext.to_vec())?)
  }
}

pub fn validate_url(raw: &str) -> Result<Url, &'static str> {
  let url = Url::parse(raw).map_err(|_| "invalid URL")?;
  if url.scheme() != "https" {
    return Err("webhook URL must use HTTPS");
  }
  let blocked = match url.host() {
    None => return Err("webhook URL must have a host"),
    Some(url::Host::Ipv4(ip)) => is_internal_ip(IpAddr::V4(ip)),
    Some(url::Host::Ipv6(ip)) => is_internal_ip(IpAddr::V6(ip)),
    Some(url::Host::Domain(domain)) => {
      let domain = domain.trim_end_matches('.');
      domain == "localhost"
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
        || domain.ends_with(".internal")
    }
  };
  if blocked {
    return Err("webhook URL must not target private or internal hosts");
  }
  Ok(url)
}

fn is_internal_ip(ip: IpAddr) -> bool {
  match ip {
    IpAddr::V4(v4) => {
      let [a, b, ..] = v4.octets();
      v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || (a == 100 && (b & 0xc0) == 64)
    }
    IpAddr::V6(v6) => {
      if let Some(v4) = v6.to_ipv4_mapped() {
        return is_internal_ip(IpAddr::V4(v4));
      }
      let first = v6.segments()[0];
      v6.is_loopback()
        || v6.is_unspecified()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
    }
  }
}

#[derive(Clone)]
pub struct Webhooks {
  queue: Option<Queue>,
  key: WebhookSecretKey,
  registry_url: Url,
}

impl Webhooks {
  pub fn new(
    queue: Option<Queue>,
    key: WebhookSecretKey,
    registry_url: Url,
  ) -> Self {
    Self {
      queue,
      key,
      registry_url,
    }
  }

  pub fn key(&self) -> &WebhookSecretKey {
    &self.key
  }

  pub fn queue(&self) -> Option<&Queue> {
    self.queue.as_ref()
  }

  #[instrument(name = "webhooks::enqueue", skip(self, db))]
  pub async fn enqueue(&self, db: &Database, delivery_ids: Vec<Uuid>) {
    if delivery_ids.is_empty() {
      return;
    }
    join_all(delivery_ids.into_iter().map(|id| async move {
      match &self.queue {
        Some(queue) => {
          let body = serde_json::to_vec(&WebhookDispatchTask { id }).unwrap();
          if let Err(err) = queue.send(body.into()).await {
            tracing::error!(
              delivery_id = %id,
              "failed to enqueue webhook delivery, leaving it for the sweeper: {err:?}"
            );
          }
        }
        None => {
          if let Err(err) = self.deliver(db, id, 1).await {
            tracing::error!(
              delivery_id = %id,
              "failed to deliver webhook inline: {err:?}"
            );
          }
        }
      }
    }))
    .await;
  }

  #[instrument(name = "webhooks::deliver", skip(self, db), err)]
  pub async fn deliver(
    &self,
    db: &Database,
    id: Uuid,
    max_attempts: i32,
  ) -> Result<bool, anyhow::Error> {
    let Some(webhook) = db.get_webhook_for_dispatch(id).await? else {
      return Ok(true);
    };
    if matches!(
      webhook.status,
      WebhookDeliveryStatus::Success | WebhookDeliveryStatus::Failure
    ) {
      return Ok(true);
    }

    let (body, signature) = match webhook.payload_format {
      WebhookPayloadFormat::Json => {
        let body = serde_json::to_value(&webhook.payload)?;
        let signature = match &webhook.secret {
          Some(secret) => match self.key.decrypt(secret) {
            Ok(secret) => Some(sign(&secret, &serde_json::to_vec(&body)?)),
            Err(err) => {
              return self
                .record(
                  db,
                  id,
                  failed(err.to_string(), json!({}), body),
                  max_attempts,
                )
                .await;
            }
          },
          None => None,
        };
        (body, signature)
      }
      WebhookPayloadFormat::Discord => {
        let embed = Embed::new(&webhook.payload, &self.registry_url);
        let body = json!({
          "username": "JSR",
          "avatar_url": self.registry_url.join("logo-square.png")?,
          "embeds": [embed],
        });
        (body, None)
      }
      WebhookPayloadFormat::Slack => {
        let embed = Embed::new(&webhook.payload, &self.registry_url);
        let body = json!({
          "attachments": [{
            "fallback": embed.description,
            "color": format!("#{:06x}", embed.color),
            "blocks": [{
              "type": "section",
              "text": {
                "type": "mrkdwn",
                "text": format!("*<{}|{}>*\n{}", embed.url, embed.title, embed.description),
              },
            }],
          }],
        });
        (body, None)
      }
    };

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
      reqwest::header::CONTENT_TYPE,
      reqwest::header::HeaderValue::from_static("application/json"),
    );
    headers.insert(
      reqwest::header::USER_AGENT,
      reqwest::header::HeaderValue::from_static(USER_AGENT),
    );
    let event = serde_json::to_value(webhook.event)?;
    headers.insert("x-jsr-event", event.as_str().unwrap().parse()?);
    headers.insert("x-jsr-event-id", webhook.event_id.to_string().parse()?);
    if let Some(signature) = signature {
      headers.insert("x-jsr-signature", signature.parse()?);
    }
    let request_headers = headers_to_json(&headers);

    let url = match validate_url(&webhook.url) {
      Ok(url) => url,
      Err(err) => {
        return self
          .record(
            db,
            id,
            failed(err.to_owned(), request_headers, body),
            max_attempts,
          )
          .await;
      }
    };

    let response = send(url, headers, serde_json::to_vec(&body)?).await;
    let result = match response {
      Ok((status, response_headers, response_body)) => WebhookDeliveryResult {
        status: if status.is_success() {
          WebhookDeliveryStatus::Success
        } else {
          WebhookDeliveryStatus::Failure
        },
        request_headers,
        request_body: body,
        response_http_code: Some(status.as_u16() as i32),
        response_headers: Some(response_headers),
        response_body: Some(response_body),
        error: None,
      },
      Err(err) => failed(err, request_headers, body),
    };
    self.record(db, id, result, max_attempts).await
  }

  async fn record(
    &self,
    db: &Database,
    id: Uuid,
    result: WebhookDeliveryResult,
    max_attempts: i32,
  ) -> Result<bool, anyhow::Error> {
    let status = db.record_webhook_delivery(id, result, max_attempts).await?;
    Ok(status != WebhookDeliveryStatus::Retrying)
  }
}

fn failed(
  error: String,
  request_headers: serde_json::Value,
  request_body: serde_json::Value,
) -> WebhookDeliveryResult {
  WebhookDeliveryResult {
    status: WebhookDeliveryStatus::Failure,
    request_headers,
    request_body,
    response_http_code: None,
    response_headers: None,
    response_body: None,
    error: Some(error),
  }
}

fn sign(secret: &str, body: &[u8]) -> String {
  let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
  let tag = hmac::sign(&key, body);
  let mut out = String::with_capacity(7 + tag.as_ref().len() * 2);
  out.push_str("sha256=");
  for byte in tag.as_ref() {
    out.push_str(&format!("{byte:02x}"));
  }
  out
}

fn webhook_http_client() -> &'static reqwest::Client {
  static CLIENT: std::sync::OnceLock<reqwest::Client> =
    std::sync::OnceLock::new();
  CLIENT.get_or_init(|| {
    reqwest::Client::builder()
      .user_agent(USER_AGENT)
      .redirect(reqwest::redirect::Policy::none())
      .connect_timeout(Duration::from_secs(10))
      .build()
      .expect("failed to build webhook reqwest client")
  })
}

async fn send(
  url: Url,
  headers: reqwest::header::HeaderMap,
  body: Vec<u8>,
) -> Result<(reqwest::StatusCode, serde_json::Value, String), String> {
  let request = webhook_http_client()
    .post(url)
    .headers(headers)
    .body(body)
    .timeout(REQUEST_TIMEOUT)
    .build()
    .map_err(|err| err.to_string())?;
  #[cfg(target_arch = "wasm32")]
  let mut response =
    crate::worker_js::fetch_limited(request, false, MAX_RESPONSE_BODY).await?;
  #[cfg(not(target_arch = "wasm32"))]
  let mut response = webhook_http_client()
    .execute(request)
    .await
    .map_err(|err| err.to_string())?;

  let status = response.status();
  let headers = headers_to_json(response.headers());
  let mut body = Vec::new();
  while body.len() < MAX_RESPONSE_BODY
    && let Some(chunk) =
      response.chunk().await.map_err(|err| err.to_string())?
  {
    let remaining = MAX_RESPONSE_BODY - body.len();
    body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
  }
  Ok((status, headers, String::from_utf8_lossy(&body).into_owned()))
}

fn headers_to_json(headers: &reqwest::header::HeaderMap) -> serde_json::Value {
  let mut map = HashMap::<&str, Vec<&str>>::new();
  for (name, value) in headers {
    if let Ok(value) = value.to_str() {
      map.entry(name.as_str()).or_default().push(value);
    }
  }
  serde_json::to_value(map).unwrap()
}

#[derive(Serialize)]
struct Embed {
  color: u32,
  title: &'static str,
  url: String,
  description: String,
}

impl Embed {
  fn new(payload: &WebhookPayload, registry_url: &Url) -> Self {
    const GREEN: u32 = 0x22c55e;
    const YELLOW: u32 = 0xf7df1e;
    const RED: u32 = 0xef4444;

    let url = registry_url.as_str().trim_end_matches('/');
    match payload {
      WebhookPayload::PackageVersionNpmTarballReady {
        scope,
        package,
        version,
      } => Self {
        color: GREEN,
        title: "npm tarball ready",
        url: format!("{url}/@{scope}/{package}/{version}"),
        description: format!(
          "The npm tarball for @{scope}/{package}@{version} is ready"
        ),
      },
      WebhookPayload::PackageVersionPublished {
        scope,
        package,
        version,
        ..
      } => Self {
        color: GREEN,
        title: "Package version published",
        url: format!("{url}/@{scope}/{package}/{version}"),
        description: format!("@{scope}/{package}@{version} has been published"),
      },
      WebhookPayload::PackageVersionYanked {
        scope,
        package,
        version,
        yanked,
      } => Self {
        color: if *yanked { RED } else { GREEN },
        title: if *yanked {
          "Package version yanked"
        } else {
          "Package version unyanked"
        },
        url: format!("{url}/@{scope}/{package}/{version}"),
        description: format!(
          "@{scope}/{package}@{version} has been {}",
          if *yanked { "yanked" } else { "unyanked" }
        ),
      },
      WebhookPayload::PackageVersionDeleted {
        scope,
        package,
        version,
      } => Self {
        color: RED,
        title: "Package version deleted",
        url: format!("{url}/@{scope}/{package}"),
        description: format!("@{scope}/{package}@{version} has been deleted"),
      },
      WebhookPayload::ScopePackageCreated { scope, package } => Self {
        color: GREEN,
        title: "Package created",
        url: format!("{url}/@{scope}/{package}"),
        description: format!("@{scope}/{package} has been created"),
      },
      WebhookPayload::ScopePackageDeleted { scope, package } => Self {
        color: RED,
        title: "Package deleted",
        url: format!("{url}/@{scope}"),
        description: format!("@{scope}/{package} has been deleted"),
      },
      WebhookPayload::ScopePackageArchived {
        scope,
        package,
        archived,
      } => Self {
        color: YELLOW,
        title: if *archived {
          "Package archived"
        } else {
          "Package unarchived"
        },
        url: format!("{url}/@{scope}/{package}"),
        description: format!(
          "@{scope}/{package} has been {}",
          if *archived { "archived" } else { "unarchived" }
        ),
      },
      WebhookPayload::ScopeMemberAdded { scope, user_id } => Self {
        color: GREEN,
        title: "Scope member added",
        url: format!("{url}/@{scope}/~/members"),
        description: format!("User {user_id} has been added to @{scope}"),
      },
      WebhookPayload::ScopeMemberRemoved { scope, user_id } => Self {
        color: RED,
        title: "Scope member removed",
        url: format!("{url}/@{scope}/~/members"),
        description: format!("User {user_id} has been removed from @{scope}"),
      },
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn key() -> WebhookSecretKey {
    WebhookSecretKey::from_base64(
      "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .unwrap()
  }

  #[test]
  fn secret_round_trip() {
    let key = key();
    let encrypted = key.encrypt("my secret");
    assert_ne!(encrypted, key.encrypt("my secret"));
    assert_eq!(key.decrypt(&encrypted).unwrap(), "my secret");
  }

  #[test]
  fn secret_tampering_detected() {
    let key = key();
    let mut data = base64::engine::general_purpose::STANDARD
      .decode(key.encrypt("my secret"))
      .unwrap();
    *data.last_mut().unwrap() ^= 1;
    let tampered = base64::engine::general_purpose::STANDARD.encode(data);
    assert!(key.decrypt(&tampered).is_err());
  }

  #[test]
  fn signature() {
    assert_eq!(
      sign("secret", b"{}"),
      "sha256=77325902caca812dc259733aacd046b73817372c777b8d95b402647474516e13"
    );
  }

  #[test]
  fn url_validation() {
    assert!(validate_url("https://example.com/hook").is_ok());
    assert!(validate_url("http://example.com/hook").is_err());
    assert!(validate_url("https://localhost/hook").is_err());
    assert!(validate_url("https://foo.localhost/hook").is_err());
    assert!(validate_url("https://metadata.google.internal/").is_err());
    assert!(validate_url("https://printer.local/").is_err());
    assert!(validate_url("https://10.0.0.1/").is_err());
    assert!(validate_url("https://169.254.169.254/").is_err());
    assert!(validate_url("https://100.64.0.1/").is_err());
    assert!(validate_url("https://127.0.0.1/").is_err());
    assert!(validate_url("https://[::1]/").is_err());
    assert!(validate_url("https://[::ffff:10.0.0.1]/").is_err());
    assert!(validate_url("https://[fd00::1]/").is_err());
    assert!(validate_url("https://1.1.1.1/").is_ok());
  }
}
