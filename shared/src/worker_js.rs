// Copyright 2024 the JSR authors. All rights reserved. MIT license.
//! Workers can't open TCP sockets to Cloudflare's IP ranges (R2, the
//! Cloudflare API, Turnstile), so on the worker outbound HTTP goes through
//! `fetch` and R2 through bucket bindings. Those calls are made with the
//! current span active, so the runtime's spans for them nest under it.

use std::cell::Cell;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::task::Context;
use std::task::Poll;

use bytes::Bytes;
use futures::StreamExt;
use js_sys::Reflect;
use js_sys::Uint8Array;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::io::ReadBuf;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use worker::send::SendFuture;
use worker::send::SendWrapper;

use crate::worker_spans::in_current;
use crate::worker_spans::instrument_current;

thread_local! {
  // A `Cell`, not a `RefCell`: a JS exception or emscripten abort that
  // unwinds through wasm frames can skip Rust destructors (imports are
  // nounwind), so a `RefCell` borrow could stay set and make every later
  // `set_env` panic.
  static ENV: Cell<Option<JsValue>> = const { Cell::new(None) };
}

/// The env of the request that most recently started on this isolate.
fn env() -> Option<JsValue> {
  ENV.with(|cell| {
    let env = cell.take();
    cell.set(env.clone());
    env
  })
}

tokio::task_local! {
  static BACKGROUND: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>;
}

pub fn spawn_background(fut: impl Future<Output = ()> + Send + 'static) {
  match BACKGROUND.try_with(Arc::clone) {
    Ok(tasks) => {
      let handle = tokio::spawn(BACKGROUND.scope(tasks.clone(), fut));
      tasks.lock().unwrap().push(handle);
    }
    Err(_) => {
      tokio::spawn(fut);
    }
  }
}

pub async fn with_background<T>(fut: impl Future<Output = T>) -> T {
  let tasks = Arc::<Mutex<Vec<_>>>::default();
  BACKGROUND
    .scope(tasks.clone(), async {
      let output = fut.await;
      loop {
        let handles = std::mem::take(&mut *tasks.lock().unwrap());
        if handles.is_empty() {
          break output;
        }
        for handle in handles {
          let _ = handle.await;
        }
      }
    })
    .await
}

pub fn set_env(env: JsValue) {
  ENV.with(|cell| cell.set(Some(env)));
}

/// The Hyperdrive binding's connection string. Only its credentials and
/// database name are used: connections go through the binding's `connect()`
/// (see [`WorkerConnect`]), never to the host in it.
pub fn hyperdrive_database_url() -> Option<String> {
  let binding = Reflect::get(&env()?, &"HYPERDRIVE".into()).ok()?;
  Reflect::get(&binding, &"connectionString".into())
    .ok()?
    .as_string()
}

pub(crate) fn js_error(err: JsValue) -> String {
  err
    .dyn_ref::<js_sys::Error>()
    .map(|err| String::from(err.message()))
    .unwrap_or_else(|| format!("{err:?}"))
}

async fn resolve(
  promise: Result<js_sys::Promise, JsValue>,
) -> Result<JsValue, String> {
  JsFuture::from(promise.map_err(js_error)?)
    .await
    .map_err(js_error)
}

pub fn body_stream(
  stream: web_sys::ReadableStream,
) -> impl futures::Stream<Item = io::Result<Bytes>> + Send + 'static {
  futures::stream::try_unfold(
    SendWrapper(worker::ByteStream::from(stream)),
    |mut stream| {
      SendFuture::new(async move {
        match stream.0.next().await {
          Some(Ok(chunk)) => Ok(Some((Bytes::from(chunk), stream))),
          Some(Err(err)) => Err(io::Error::other(err.to_string())),
          None => Ok(None),
        }
      })
    },
  )
}

fn latin1(bytes: &[u8]) -> String {
  bytes.iter().map(|&byte| char::from(byte)).collect()
}

fn from_latin1(value: &str) -> Option<Vec<u8>> {
  value.chars().map(|c| u8::try_from(c).ok()).collect()
}

/// Sends `request` with the runtime's `fetch`. A failure to get any response is
/// returned as a `502 Bad Gateway`, so callers treat it like an upstream error.
pub async fn fetch(
  request: reqwest::Request,
  follow_redirects: bool,
  decode_body: bool,
) -> reqwest::Response {
  match SendFuture::new(fetch_inner(request, follow_redirects, decode_body))
    .await
  {
    Ok(response) => response,
    Err(err) => {
      tracing::error!("fetch failed: {err}");
      hyper::http::Response::builder()
        .status(hyper::StatusCode::BAD_GATEWAY)
        .body(err)
        .unwrap()
        .into()
    }
  }
}

async fn fetch_inner(
  request: reqwest::Request,
  follow_redirects: bool,
  decode_body: bool,
) -> Result<reqwest::Response, String> {
  let headers = web_sys::Headers::new().map_err(js_error)?;
  for (name, value) in request.headers() {
    headers
      .append(name.as_str(), &latin1(value.as_bytes()))
      .map_err(js_error)?;
  }
  if !request.headers().contains_key(hyper::header::USER_AGENT) {
    headers
      .append("user-agent", crate::util::USER_AGENT)
      .map_err(js_error)?;
  }
  let init = web_sys::RequestInit::new();
  init.set_method(request.method().as_str());
  init.set_headers(&headers);
  if !follow_redirects {
    init.set_redirect(web_sys::RequestRedirect::Manual);
  }
  if let Some(body) = request.body() {
    let body = body
      .as_bytes()
      .ok_or_else(|| "request body is not buffered".to_string())?;
    init.set_body(&Uint8Array::from(body));
  }
  if let Some(timeout) = request.timeout() {
    let signal = web_sys::AbortSignal::timeout_with_u32(
      timeout.as_millis().try_into().unwrap_or(u32::MAX),
    );
    init.set_signal(Some(&signal));
  }
  if !decode_body {
    Reflect::set(&init, &"encodeResponseBody".into(), &"manual".into())
      .map_err(js_error)?;
  }
  let global: web_sys::WorkerGlobalScope = js_sys::global().unchecked_into();
  let response: web_sys::Response = resolve(Ok(in_current(|| {
    global.fetch_with_str_and_init(request.url().as_str(), &init)
  })))
  .await?
  .unchecked_into();
  let mut builder = hyper::http::Response::builder().status(response.status());
  let entries = js_sys::try_iter(&response.headers())
    .map_err(js_error)?
    .into_iter()
    .flatten();
  for entry in entries {
    let pair = js_sys::Array::from(&entry.map_err(js_error)?);
    let (Some(name), Some(value)) =
      (pair.get(0).as_string(), pair.get(1).as_string())
    else {
      continue;
    };
    // `fetch` has already decoded the body.
    if decode_body && (name == "content-encoding" || name == "content-length") {
      continue;
    }
    if let Some(value) = from_latin1(&value)
      .and_then(|value| hyper::http::HeaderValue::from_bytes(&value).ok())
    {
      builder = builder.header(name, value);
    }
  }
  let body = match response.body() {
    Some(stream) => reqwest::Body::wrap_stream(body_stream(stream)),
    None => reqwest::Body::from(Bytes::new()),
  };
  Ok(builder.body(body).map_err(|err| err.to_string())?.into())
}

#[derive(Clone)]
pub struct ResponseStream(pub SendWrapper<web_sys::ReadableStream>);

async fn retry<T, Fut>(mut op: impl FnMut() -> Fut) -> Result<T, String>
where
  Fut: Future<Output = Result<T, String>>,
{
  let mut delay = std::time::Duration::from_millis(100);
  for _ in 0..2 {
    match op().await {
      Ok(value) => return Ok(value),
      Err(err) => tracing::warn!("R2 binding failed, retrying: {err}"),
    }
    tokio::time::sleep(delay).await;
    delay *= 4;
  }
  op().await
}

/// The R2 binding for a bucket, named `R2_<bucket name with - as _>`.
#[derive(Clone)]
pub struct R2Bucket(SendWrapper<worker::Bucket>);

impl R2Bucket {
  pub fn new(bucket_name: &str) -> Option<Self> {
    let binding = format!("R2_{}", bucket_name.replace('-', "_"));
    let value = Reflect::get(&env()?, &binding.into()).ok()?;
    (!value.is_undefined()).then(|| Self(SendWrapper(value.unchecked_into())))
  }

  pub async fn get(
    &self,
    key: &str,
    offset: Option<usize>,
  ) -> Result<Option<Bytes>, String> {
    retry(move || {
      SendFuture::new(instrument_current(async move {
        let mut get = self.0.get(key);
        if let Some(offset) = offset {
          get = get.range(worker::Range::OffsetToEnd {
            offset: offset as u64,
          });
        }
        let Some(object) = get.execute().await.map_err(|e| e.to_string())?
        else {
          return Ok(None);
        };
        let Some(body) = object.body() else {
          return Ok(Some(Bytes::new()));
        };
        let bytes = body.bytes().await.map_err(|e| e.to_string())?;
        Ok(Some(Bytes::from(bytes)))
      }))
    })
    .await
  }

  pub async fn get_stream(
    &self,
    key: &str,
  ) -> Result<Option<ResponseStream>, String> {
    retry(move || {
      SendFuture::new(instrument_current(async move {
        let Some(object) =
          self.0.get(key).execute().await.map_err(|e| e.to_string())?
        else {
          return Ok(None);
        };
        let Some(body) = object.body() else {
          return Err(format!("R2 object {key} has no body"));
        };
        match body.response_body().map_err(|e| e.to_string())? {
          worker::ResponseBody::Stream(stream) => {
            Ok(Some(ResponseStream(SendWrapper(stream))))
          }
          _ => Err(format!("R2 object {key} has no body stream")),
        }
      }))
    })
    .await
  }

  pub async fn put(
    &self,
    key: &str,
    data: &[u8],
    content_type: Option<&str>,
    cache_control: Option<&str>,
    content_encoding: &str,
  ) -> Result<(), String> {
    retry(move || {
      SendFuture::new(instrument_current(async move {
        self
          .0
          .put(key, data.to_vec())
          .http_metadata(worker::HttpMetadata {
            content_type: content_type.map(str::to_string),
            cache_control: cache_control.map(str::to_string),
            content_encoding: Some(content_encoding.to_string()),
            ..Default::default()
          })
          .execute()
          .await
          .map_err(|e| e.to_string())?;
        Ok(())
      }))
    })
    .await
  }

  pub async fn delete(&self, key: &str) -> Result<(), String> {
    retry(move || {
      SendFuture::new(instrument_current(async move {
        self.0.delete(key).await.map_err(|e| e.to_string())
      }))
    })
    .await
  }

  pub async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
    retry(move || {
      SendFuture::new(instrument_current(async move {
        let mut keys = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
          let mut list = self.0.list().prefix(prefix);
          if let Some(cursor) = cursor.take() {
            list = list.cursor(cursor);
          }
          let page = list.execute().await.map_err(|e| e.to_string())?;
          keys.extend(page.objects().iter().map(|object| object.key()));
          if !page.truncated() {
            return Ok(keys);
          }
          cursor = page.cursor();
        }
      }))
    })
    .await
  }
}

/// Opens database connections through the Hyperdrive binding's `connect()`,
/// and runs the Postgres protocol over that socket: deployed bindings have no
/// address the worker could reach with a plain socket. Hyperdrive terminates
/// TLS to the database, so this hop is plaintext.
///
/// Without a binding (`wrangler dev` against a local Postgres), connects over
/// TCP to the host in `DATABASE_URL`, which has to be an IP address.
pub struct WorkerConnect;

impl deadpool_postgres::Connect for WorkerConnect {
  fn connect(
    &self,
    pg_config: &tokio_postgres::Config,
  ) -> Pin<
    Box<
      dyn Future<
          Output = Result<
            (tokio_postgres::Client, tokio::task::JoinHandle<()>),
            tokio_postgres::Error,
          >,
        > + Send
        + '_,
    >,
  > {
    let pg_config = pg_config.clone();
    Box::pin(SendFuture::new(async move {
      let binding = env()
        .and_then(|env| Reflect::get(&env, &"HYPERDRIVE".into()).ok())
        .filter(|binding| !binding.is_undefined());
      if let Some(binding) = binding {
        let hyperdrive: worker::Hyperdrive = binding.unchecked_into();
        match in_current(|| hyperdrive.connect()) {
          Ok(socket) => {
            let (client, connection) =
              pg_config.connect_raw(socket, tokio_postgres::NoTls).await?;
            Ok((client, spawn_connection(connection)))
          }
          Err(err) => {
            let (client, connection) = pg_config
              .connect_raw(
                FailedSocket(format!("Hyperdrive connect: {err}")),
                tokio_postgres::NoTls,
              )
              .await?;
            Ok((client, spawn_connection(connection)))
          }
        }
      } else {
        // A failure to connect is returned by the socket's first read, so it
        // surfaces as the connection's error.
        match local_socket(&pg_config).await {
          Ok(stream) => {
            let (client, connection) =
              pg_config.connect_raw(stream, tokio_postgres::NoTls).await?;
            Ok((client, spawn_connection(connection)))
          }
          Err(err) => {
            let (client, connection) = pg_config
              .connect_raw(FailedSocket(err), tokio_postgres::NoTls)
              .await?;
            Ok((client, spawn_connection(connection)))
          }
        }
      }
    }))
  }
}

fn spawn_connection(
  connection: impl Future<Output = Result<(), tokio_postgres::Error>> + 'static,
) -> tokio::task::JoinHandle<()> {
  tokio::spawn(SendFuture::new(async move {
    if let Err(err) = connection.await {
      tracing::error!("database connection failed: {err}");
    }
  }))
}

/// A TCP socket to the first host in the config.
async fn local_socket(
  pg_config: &tokio_postgres::Config,
) -> Result<tokio::net::TcpStream, String> {
  let Some(tokio_postgres::config::Host::Tcp(host)) =
    pg_config.get_hosts().first()
  else {
    return Err("DATABASE_URL has no TCP host".to_string());
  };
  let port = pg_config.get_ports().first().copied().unwrap_or(5432);
  tokio::net::TcpStream::connect((host.as_str(), port))
    .await
    .map_err(|err| format!("connecting to {host}:{port}: {err}"))
}

/// Fails every read and write with the reason the socket couldn't be opened.
struct FailedSocket(String);

impl AsyncRead for FailedSocket {
  fn poll_read(
    self: Pin<&mut Self>,
    _: &mut Context<'_>,
    _: &mut ReadBuf<'_>,
  ) -> Poll<io::Result<()>> {
    Poll::Ready(Err(io::Error::other(self.0.clone())))
  }
}

impl AsyncWrite for FailedSocket {
  fn poll_write(
    self: Pin<&mut Self>,
    _: &mut Context<'_>,
    _: &[u8],
  ) -> Poll<io::Result<usize>> {
    Poll::Ready(Err(io::Error::other(self.0.clone())))
  }

  fn poll_flush(
    self: Pin<&mut Self>,
    _: &mut Context<'_>,
  ) -> Poll<io::Result<()>> {
    Poll::Ready(Err(io::Error::other(self.0.clone())))
  }

  fn poll_shutdown(
    self: Pin<&mut Self>,
    _: &mut Context<'_>,
  ) -> Poll<io::Result<()>> {
    Poll::Ready(Ok(()))
  }
}
