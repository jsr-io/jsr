// Copyright 2024 the JSR authors. All rights reserved. MIT license.

use crate::errors::SharedError;
use axum::body::Body;
use futures::FutureExt;
use hyper::Request;
use hyper::Response;
use hyper::StatusCode;
use hyper::header;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::future::Future;
use std::pin::Pin;

pub type HandlerFuture<D, E> =
  Pin<Box<dyn Future<Output = Result<D, E>> + Send>>;

/// Wrap an endpoint handler converting it's success return value into a JSON response
///
/// Uses [`respond_json`] under the hood, with a 200 status code.
pub fn json<D, H, HF, E>(
  handler: H,
) -> impl Fn(Request<Body>) -> HandlerFuture<Response<Body>, E>
+ Clone
+ Send
+ Sync
+ 'static
where
  D: Serialize,
  H: Fn(Request<Body>) -> HF + Clone + Send + Sync + 'static,
  HF: Future<Output = Result<D, E>> + Send + 'static,
{
  move |req: Request<Body>| {
    let fut = handler(req);
    async move {
      let data = fut.await?;
      Ok::<Response<Body>, E>(respond_json(&data, StatusCode::OK))
    }
    .boxed()
  }
}

pub fn respond_json<V: ?Sized + Serialize>(
  value: &V,
  status_code: StatusCode,
) -> Response<Body> {
  let body = serde_json::to_string(value).unwrap();
  create_response(status_code, "application/json", body)
}

pub fn create_response<B>(
  status: StatusCode,
  mime: &str, // TODO mime::Mime,
  body: B,
) -> Response<Body>
where
  B: Into<Body>,
{
  Response::builder()
    .status(status)
    .header(header::CONTENT_TYPE, mime)
    .body(body.into())
    .expect("expected to be able to create response")
}

/// Wrap a handler so its response is explicitly uncacheable
pub async fn decode_json<T>(req: &mut Request<Body>) -> Result<T, SharedError>
where
  T: DeserializeOwned,
{
  let bytes = axum::body::to_bytes(std::mem::take(req.body_mut()), usize::MAX)
    .await
    .map_err(anyhow::Error::from)?;
  let data = serde_json::from_slice(&bytes).map_err(|error| {
    SharedError::MalformedRequest {
      msg: error.to_string().into(),
    }
  })?;
  Ok(data)
}

pub const USER_AGENT: &str = "JSR";

/// Sends requests through the runtime's `fetch` on the worker, which can't open
/// sockets to Cloudflare's IP ranges.
pub trait Fetch {
  fn fetch(
    self,
  ) -> impl Future<Output = reqwest::Result<reqwest::Response>> + Send;
}

impl Fetch for reqwest::RequestBuilder {
  async fn fetch(self) -> reqwest::Result<reqwest::Response> {
    #[cfg(target_arch = "wasm32")]
    return Ok(crate::worker_js::fetch(self.build()?, true, true).await);
    #[cfg(not(target_arch = "wasm32"))]
    self.send().await
  }
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn spawn_blocking<T: Send + 'static>(
  f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
  tokio::task::spawn_blocking(f).await
}

#[cfg(target_arch = "wasm32")]
pub async fn spawn_blocking<Fut: Future>(
  f: impl FnOnce() -> Fut,
) -> Result<Fut::Output, tokio::task::JoinError> {
  Ok(crate::worker_js::AssertSend(f()).await)
}

pub fn spawn_background<F>(fut: F)
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  #[cfg(target_arch = "wasm32")]
  crate::worker_js::spawn_background(async move {
    fut.await;
  });
  #[cfg(not(target_arch = "wasm32"))]
  tokio::spawn(fut);
}

/// A shared `reqwest::Client` for all outbound HTTP requests. Reusing a single
/// client avoids per-request connection pool and TLS session allocation.
pub fn shared_http_client() -> &'static reqwest::Client {
  static CLIENT: std::sync::OnceLock<reqwest::Client> =
    std::sync::OnceLock::new();
  CLIENT.get_or_init(|| {
    reqwest::Client::builder()
      .user_agent(USER_AGENT)
      .connect_timeout(std::time::Duration::from_secs(10))
      .build()
      .expect("failed to build shared reqwest client")
  })
}
#[derive(Clone)]
pub struct LicenseStore(());

impl LicenseStore {
  /// Check if a license identifier is recognized, either as a primary key
  /// or as an alias of another license (e.g. GPL-3.0-or-later is an alias
  /// of GPL-3.0-only because they share the same license text).
  pub fn is_recognized(&self, name: &str) -> bool {
    static LICENSE_IDS: &[&str] =
      include!(concat!(env!("OUT_DIR"), "/license_ids.rs"));
    LICENSE_IDS.binary_search(&name).is_ok()
  }

  pub fn detect(&self, text: &str) -> Option<String> {
    let (name, score) = license_tables::best_match(text)?;
    (score > 0.8).then(|| name.to_string())
  }
}

mod license_tables {
  static NAMES: &str =
    include_str!(concat!(env!("OUT_DIR"), "/license_names.txt"));
  static GRAMS: &str =
    include_str!(concat!(env!("OUT_DIR"), "/license_grams.txt"));
  static GRAM_ENDS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/license_gram_ends.bin"));
  static ENTRIES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/license_entries.bin"));
  static PAIRS: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/license_pairs.bin"));

  fn u32_at(bytes: &[u8], index: usize) -> u32 {
    u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
  }

  fn gram(index: usize) -> &'static str {
    let start = if index == 0 {
      0
    } else {
      u32_at(GRAM_ENDS, index - 1) as usize
    };
    &GRAMS[start..u32_at(GRAM_ENDS, index) as usize]
  }

  fn gram_id(text: &str) -> Option<usize> {
    let mut low = 0;
    let mut high = GRAM_ENDS.len() / 4;
    while low < high {
      let mid = (low + high) / 2;
      match gram(mid).cmp(text) {
        std::cmp::Ordering::Less => low = mid + 1,
        std::cmp::Ordering::Greater => high = mid,
        std::cmp::Ordering::Equal => return Some(mid),
      }
    }
    None
  }

  pub fn best_match(text: &str) -> Option<(&'static str, f32)> {
    let text = askalono::TextData::new(text);
    let words = text.text_processed()?.split(' ').collect::<Vec<_>>();
    let mut counts = vec![0u32; GRAM_ENDS.len() / 4];
    let mut size = 0usize;
    for pair in words.windows(2) {
      size += 1;
      if let Some(id) = gram_id(&format!("{} {}", pair[0], pair[1])) {
        counts[id] += 1;
      }
    }

    let mut best: Option<(u32, f32)> = None;
    let mut start = 0;
    for entry in ENTRIES.as_chunks::<12>().0 {
      let end = u32_at(entry, 0) as usize;
      let entry_size = u32_at(entry, 1) as usize;
      let license = u32_at(entry, 2);
      let score = if size == 0 || entry_size == 0 {
        0.0
      } else {
        let matches = PAIRS[start * 4..end * 4]
          .as_chunks::<4>()
          .0
          .iter()
          .map(|pair| {
            let pair = u32::from_le_bytes(*pair);
            (pair & 127).min(counts[(pair >> 7) as usize])
          })
          .sum::<u32>();
        (2.0 * matches as f32) / ((entry_size + size) as f32)
      };
      if best.is_none_or(|(_, best_score)| score > best_score) {
        best = Some((license, score));
      }
      start = end;
    }

    let (license, score) = best?;
    Some((NAMES.split('\n').nth(license as usize)?, score))
  }
}

pub fn license_store() -> LicenseStore {
  LicenseStore(())
}
