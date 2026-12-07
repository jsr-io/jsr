// Copyright 2024 the JSR authors. All rights reserved. MIT license.
//! Mirrors `tracing` spans into Workers custom trace spans, so they show up in
//! the request's trace next to the runtime's own `fetch` and binding spans.

use std::fmt::Debug;
use std::future::Future;

use tracing::Event;
use tracing::Level;
use tracing::Subscriber;
use tracing::field::Field;
use tracing::field::Visit;
use tracing::span;
use tracing_subscriber::Layer;
use tracing_subscriber::Registry;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;
use worker::observability;
use worker::observability::AttributeValue;
use worker::observability::SpanStatus;
use worker::send::SendWrapper;

#[derive(Clone)]
struct Span(observability::Span);

impl Span {
  fn start(name: &str) -> Option<Self> {
    Some(Self(observability::start_span(name)))
  }

  fn active() -> Option<Self> {
    observability::active_span().map(Self)
  }

  fn in_scope<R>(&self, f: impl FnOnce() -> R) -> R {
    self.0.in_scope(f)
  }

  fn is_traced(&self) -> bool {
    self.0.is_traced()
  }

  fn trace_id(&self) -> Option<String> {
    Some(self.0.span_context().trace_id)
  }

  fn set_attribute(&self, key: &str, value: impl AttributeValue) {
    self.0.set_attribute(key, value);
  }

  fn set_error_status(&self, message: Option<String>) {
    self.0.set_status(SpanStatus::Error(message));
  }

  fn record_exception(&self, message: &str) {
    self.0.record_exception(message);
  }

  fn end(&self) {
    self.0.end();
  }
}

/// The Workers span of a `tracing` span, kept in its extensions.
struct WorkerSpan(SendWrapper<Span>);

pub struct WorkerSpanLayer;

impl<S> Layer<S> for WorkerSpanLayer
where
  S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
  fn on_new_span(
    &self,
    attrs: &span::Attributes<'_>,
    id: &span::Id,
    ctx: Context<'_, S>,
  ) {
    let Some(span) = ctx.span(id) else { return };
    let parent = span.parent().and_then(|parent| {
      let extensions = parent.extensions();
      extensions.get::<WorkerSpan>().map(|span| span.0.0.clone())
    });
    // The runtime parents a new span under the active one. A root span is
    // started under the invocation's span, see `fetch` in `main.rs`.
    let name = attrs.metadata().name();
    let worker_span = match parent {
      Some(parent) => parent.in_scope(|| Span::start(name)),
      None => Span::start(name),
    };
    let Some(worker_span) = worker_span else {
      return;
    };
    if worker_span.is_traced() {
      attrs.record(&mut Attributes(&worker_span));
    }
    span
      .extensions_mut()
      .insert(WorkerSpan(SendWrapper(worker_span)));
  }

  fn on_record(
    &self,
    id: &span::Id,
    values: &span::Record<'_>,
    ctx: Context<'_, S>,
  ) {
    let Some(span) = ctx.span(id) else { return };
    if let Some(WorkerSpan(SendWrapper(worker_span))) = span.extensions().get()
      && worker_span.is_traced()
    {
      values.record(&mut Attributes(worker_span));
    }
  }

  fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
    if *event.metadata().level() != Level::ERROR {
      return;
    }
    let Some(span) = ctx.event_span(event) else {
      return;
    };
    if let Some(WorkerSpan(SendWrapper(worker_span))) = span.extensions().get()
      && worker_span.is_traced()
    {
      let mut message = ErrorMessage::default();
      event.record(&mut message);
      let message = message.message.or(message.error);
      if let Some(message) = &message {
        worker_span.record_exception(message);
      }
      worker_span.set_error_status(message);
    }
  }

  fn on_close(&self, id: span::Id, ctx: Context<'_, S>) {
    let Some(span) = ctx.span(&id) else { return };
    if let Some(WorkerSpan(SendWrapper(worker_span))) = span.extensions().get()
    {
      worker_span.end();
    }
  }
}

/// Sets recorded fields as attributes of a Workers span.
struct Attributes<'a>(&'a Span);

impl Visit for Attributes<'_> {
  fn record_str(&mut self, field: &Field, value: &str) {
    match field.name() {
      // An `ok` status is final, and the request's span starts out `ok`, so
      // only errors are passed on.
      "otel.status_code" => {
        if value == "error" {
          self.0.set_error_status(None);
        }
      }
      "otel.kind" => {}
      name => {
        self.0.set_attribute(name, value);
      }
    }
  }

  fn record_bool(&mut self, field: &Field, value: bool) {
    self.0.set_attribute(field.name(), value);
  }

  // Integers become a JS `number`, so values beyond 2^53 lose precision.
  fn record_i64(&mut self, field: &Field, value: i64) {
    self.0.set_attribute(field.name(), value as f64);
  }

  fn record_u64(&mut self, field: &Field, value: u64) {
    self.0.set_attribute(field.name(), value as f64);
  }

  fn record_f64(&mut self, field: &Field, value: f64) {
    self.0.set_attribute(field.name(), value);
  }

  fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
    self.0.set_attribute(field.name(), format!("{value:?}"));
  }
}

#[derive(Default)]
struct ErrorMessage {
  message: Option<String>,
  error: Option<String>,
}

impl Visit for ErrorMessage {
  fn record_str(&mut self, field: &Field, value: &str) {
    self.record_debug(field, &format_args!("{value}"));
  }

  fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
    match field.name() {
      "message" => self.message = Some(format!("{value:?}")),
      "error" => self.error = Some(format!("{value:?}")),
      _ => {}
    }
  }
}

/// The Workers span of the current `tracing` span.
fn current() -> Option<Span> {
  tracing::Span::current()
    .with_subscriber(|(id, dispatch)| {
      let span = dispatch.downcast_ref::<Registry>()?.span(id)?;
      let extensions = span.extensions();
      extensions.get::<WorkerSpan>().map(|span| span.0.0.clone())
    })
    .flatten()
}

/// Runs `f` with the current `tracing` span's Workers span active, so the
/// runtime spans of the `fetch` and binding calls `f` makes nest under it.
pub fn in_current<R>(f: impl FnOnce() -> R) -> R {
  match current() {
    Some(span) => span.in_scope(f),
    None => f(),
  }
}

/// The trace id of the current span, if the request is being traced.
pub fn current_trace_id() -> Option<String> {
  current().filter(|span| span.is_traced())?.trace_id()
}
