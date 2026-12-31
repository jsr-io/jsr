// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use tracing::instrument;

mod args;
pub use args::EmailArgs;

pub trait Email {
  fn subject(&self) -> String;
  fn render(&self) -> Result<EmailContent, anyhow::Error>;
  fn auto_submitted(&self) -> Option<&'static str> {
    None
  }
}

#[derive(Debug)]
pub struct EmailContent {
  pub text: String,
  pub html: String,
}

/// Where an outgoing email sits in an email thread. All three fields hold RFC
/// 5322 `Message-ID`s, angle brackets included.
#[derive(Debug)]
pub struct EmailThread<'a> {
  /// The `Message-ID` the email is queued under. Callers generate this and
  /// record it; the one it is actually sent under replaces it afterwards.
  pub message_id: &'a str,
  /// The message being replied to, if any.
  pub in_reply_to: Option<String>,
  /// The conversation so far, oldest first. Mail clients use this to group the
  /// thread even when an intermediate message is missing.
  pub references: Vec<String>,
}

#[cfg(target_arch = "wasm32")]
use crate::worker_js::SendEmail;
#[cfg(target_arch = "wasm32")]
use crate::worker_js::SendEmailError;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct SendEmail(std::convert::Infallible);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct SendEmailError {
  code: Option<String>,
  message: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl SendEmail {
  fn new(_binding: &str) -> Option<Self> {
    None
  }

  async fn send(
    &self,
    _from: (&str, &str),
    _to: &str,
    _subject: &str,
    _text: &str,
    _html: &str,
    _headers: &[(&str, String)],
  ) -> Result<Option<String>, SendEmailError> {
    match self.0 {}
  }
}

const MAX_HEADER_VALUE_BYTES: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendErrorKind {
  Transient,
  Permanent,
  Throttled,
}

#[derive(Debug)]
pub struct SendError {
  pub kind: SendErrorKind,
  pub message: String,
}

impl From<SendEmailError> for SendError {
  fn from(err: SendEmailError) -> Self {
    let kind = match err.code.as_deref() {
      Some("E_RATE_LIMIT_EXCEEDED" | "E_DAILY_LIMIT_EXCEEDED") => {
        SendErrorKind::Throttled
      }
      Some(
        "E_RECIPIENT_SUPPRESSED"
        | "E_RECIPIENT_NOT_ALLOWED"
        | "E_RECIPIENT_PLAN_RESTRICTED"
        | "E_VALIDATION_ERROR"
        | "E_CONTENT_TOO_LARGE"
        | "TypeError",
      ) => SendErrorKind::Permanent,
      Some(code) if code.starts_with("E_HEADER") => SendErrorKind::Permanent,
      _ => SendErrorKind::Transient,
    };
    SendError {
      kind,
      message: match err.code {
        Some(code) => format!("{code}: {}", err.message),
        None => err.message,
      },
    }
  }
}

pub struct EmailSender {
  binding: SendEmail,
  pub from: String,
  pub from_name: String,
}

impl EmailSender {
  pub fn from_binding(
    binding: &str,
    from: String,
    from_name: String,
  ) -> Option<Self> {
    Some(Self {
      binding: SendEmail::new(binding)?,
      from,
      from_name,
    })
  }

  /// Sends an already-rendered email. Callers reach this through
  /// [`enqueue`] rather than directly, so that a failure to send retries out
  /// of band instead of failing the request that triggered the mail.
  pub async fn send_rendered(
    &self,
    to: &str,
    subject: &str,
    text: &str,
    html: &str,
    thread: Option<&EmailThread<'_>>,
    auto_submitted: Option<&str>,
  ) -> Result<Option<String>, SendError> {
    let mut headers = Vec::new();
    if let Some(thread) = thread {
      if let Some(in_reply_to) = &thread.in_reply_to {
        headers.push(("In-Reply-To", in_reply_to.clone()));
      }
      if !thread.references.is_empty() {
        headers.push(("References", references_header(&thread.references)));
      }
    }
    if let Some(auto_submitted) = auto_submitted {
      headers.push(("Auto-Submitted", auto_submitted.to_owned()));
    }

    let message_id = self
      .binding
      .send(
        (&self.from_name, &self.from),
        to,
        subject,
        text,
        html,
        &headers,
      )
      .await?;

    Ok(message_id.map(|message_id| {
      if message_id.starts_with('<') {
        message_id
      } else {
        format!("<{message_id}>")
      }
    }))
  }
}

fn references_header(references: &[String]) -> String {
  let all = references.join(" ");
  if all.len() <= MAX_HEADER_VALUE_BYTES {
    return all;
  }
  let Some((root, rest)) = references.split_first() else {
    return all;
  };
  let mut len = root.len();
  let mut kept = Vec::new();
  for id in rest.iter().rev() {
    if len + 1 + id.len() > MAX_HEADER_VALUE_BYTES {
      break;
    }
    len += 1 + id.len();
    kept.push(id.as_str());
  }
  kept.push(root);
  kept.reverse();
  kept.join(" ")
}

/// The queue that drives `/tasks/send_email`. `None` when the worker has no queue binding, where deliveries are sent inline instead (see [`enqueue`]).
pub struct EmailQueue(pub Option<crate::queue::Queue>);

/// How many times a delivery is attempted before it is abandoned. The queue
/// does its own retrying on top of this; the count here is the backstop that
/// stops a permanently undeliverable address being retried forever.
pub const MAX_EMAIL_ATTEMPTS: i32 = 8;

const EMAIL_CLAIM_SECS: i64 = 300;

/// Queues an email for delivery.
///
/// The row is committed first and the queue is nudged afterwards, so a failure
/// to reach the queue costs a delay rather than the email: the sweeper in
/// `tasks.rs` re-drives anything that never reached a terminal state. Errors
/// from the nudge are logged and swallowed for that reason — the caller's own
/// request must not fail because of an email.
///
/// With no queue binding the delivery is sent inline instead.
#[instrument(name = "emails::enqueue", skip_all, err, fields(delivery_id))]
pub async fn enqueue<T: Email>(
  db: &crate::db::Database,
  email_sender: &EmailSender,
  queue: &EmailQueue,
  to: String,
  args: T,
  thread: Option<EmailThread<'_>>,
) -> Result<uuid::Uuid, anyhow::Error> {
  let subject = args.subject();
  let content = args.render()?;

  let (message_id, in_reply_to, reference_ids) = match thread {
    Some(thread) => (
      Some(thread.message_id.to_owned()),
      thread.in_reply_to,
      thread.references,
    ),
    None => (None, None, Vec::new()),
  };

  let id = db
    .enqueue_email(crate::models::NewEmailDelivery {
      to_address: to,
      subject,
      body_text: content.text,
      body_html: content.html,
      message_id,
      in_reply_to,
      reference_ids,
      auto_submitted: args.auto_submitted().map(str::to_owned),
    })
    .await?;

  tracing::Span::current().record("delivery_id", tracing::field::display(id));

  match &queue.0 {
    Some(queue) => {
      let body = serde_json::to_vec(&SendEmailTask { id })?;
      if let Err(err) = queue.send(body.into()).await {
        tracing::error!(
          delivery_id = %id,
          "failed to enqueue email delivery task, leaving it for the sweeper: {:?}",
          err
        );
      }
    }
    None => {
      if let Err(err) = deliver(db, Some(email_sender), id).await {
        tracing::error!(
          delivery_id = %id,
          "failed to send email inline: {:?}",
          err
        );
      }
    }
  }

  Ok(id)
}

/// The body of a `/tasks/send_email` request.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SendEmailTask {
  pub id: uuid::Uuid,
}

/// Attempts one delivery, recording the outcome against the row.
///
/// Returns `Ok(true)` when the delivery reached a terminal state (sent, already
/// sent, or abandoned) and must not be retried, and `Ok(false)` when it failed
/// but is worth another attempt. The caller turns the latter into a non-2xx so
/// the queue retries.
#[instrument(name = "emails::deliver", skip(db, email_sender), err)]
pub async fn deliver(
  db: &crate::db::Database,
  email_sender: Option<&EmailSender>,
  id: uuid::Uuid,
) -> Result<bool, anyhow::Error> {
  if db.email_delivery_awaits_unsent(id).await? {
    tracing::info!(
      delivery_id = %id,
      "email delivery waits for an earlier email in its thread"
    );
    return Ok(false);
  }

  let Some(claim) = db.claim_email_delivery(id, EMAIL_CLAIM_SECS).await? else {
    // Already sent or abandoned, or another attempt holds it. The queue
    // redelivering a task it has already run must not produce a second email.
    return Ok(db.get_pending_email_delivery(id).await?.is_none());
  };
  let Some(delivery) = db.get_pending_email_delivery(id).await? else {
    return Ok(true);
  };

  // A delivery can reach a deployment that has no sender — most easily by the
  // queue dispatching to a worker that was never given the binding.
  // Recorded as an ordinary failure rather than swallowed, so it retries if the
  // configuration is fixed, and is eventually abandoned with a readable reason
  // instead of disappearing.
  let Some(email_sender) = email_sender else {
    let abandoned = db
      .record_email_delivery_failure(
        id,
        Some(claim),
        "no email sender is configured on this service",
        MAX_EMAIL_ATTEMPTS,
      )
      .await?;
    tracing::error!(
      delivery_id = %id,
      to = %delivery.to_address,
      abandoned,
      "cannot deliver email: no email sender is configured on this service"
    );
    return Ok(abandoned);
  };

  let thread = delivery
    .message_id
    .as_deref()
    .map(|message_id| EmailThread {
      message_id,
      in_reply_to: delivery.in_reply_to.clone(),
      references: delivery.reference_ids.clone(),
    });

  match email_sender
    .send_rendered(
      &delivery.to_address,
      &delivery.subject,
      &delivery.body_text,
      &delivery.body_html,
      thread.as_ref(),
      delivery.auto_submitted.as_deref(),
    )
    .await
  {
    Ok(sent_message_id) => {
      db.mark_email_delivery_sent(id, sent_message_id.as_deref())
        .await?;
      Ok(true)
    }
    Err(err) if err.kind == SendErrorKind::Throttled => {
      db.release_email_delivery(id, claim, &err.message, EMAIL_CLAIM_SECS)
        .await?;
      tracing::warn!(delivery_id = %id, "email delivery throttled, will retry: {}", err.message);
      Ok(false)
    }
    Err(err) => {
      let abandoned = db
        .record_email_delivery_failure(
          id,
          Some(claim),
          &err.message,
          if err.kind == SendErrorKind::Permanent {
            0
          } else {
            MAX_EMAIL_ATTEMPTS
          },
        )
        .await?;
      if abandoned {
        tracing::error!(
          delivery_id = %id,
          to = %delivery.to_address,
          "giving up on email delivery: {}",
          err.message
        );
      } else {
        tracing::warn!(delivery_id = %id, "email delivery failed, will retry: {}", err.message);
      }
      Ok(abandoned)
    }
  }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod test {
  use super::*;

  fn kind(code: Option<&str>) -> SendErrorKind {
    SendError::from(SendEmailError {
      code: code.map(str::to_owned),
      message: "boom".to_owned(),
    })
    .kind
  }

  #[test]
  fn send_errors_are_classified() {
    for code in ["E_RATE_LIMIT_EXCEEDED", "E_DAILY_LIMIT_EXCEEDED"] {
      assert_eq!(kind(Some(code)), SendErrorKind::Throttled, "{code}");
    }
    for code in [
      "E_RECIPIENT_SUPPRESSED",
      "E_RECIPIENT_NOT_ALLOWED",
      "E_RECIPIENT_PLAN_RESTRICTED",
      "E_VALIDATION_ERROR",
      "E_CONTENT_TOO_LARGE",
      "E_HEADER_VALUE_TOO_LONG",
      "E_HEADERS_TOO_LARGE",
      "TypeError",
    ] {
      assert_eq!(kind(Some(code)), SendErrorKind::Permanent, "{code}");
    }
    for code in [
      Some("E_INTERNAL_SERVER_ERROR"),
      Some("E_DELIVERY_FAILED"),
      None,
    ] {
      assert_eq!(kind(code), SendErrorKind::Transient, "{code:?}");
    }
  }

  #[test]
  fn references_keep_the_root_and_the_newest_ids() {
    let short = vec!["<a@jsr.io>".to_owned(), "<b@jsr.io>".to_owned()];
    assert_eq!(references_header(&short), "<a@jsr.io> <b@jsr.io>");

    let long: Vec<String> = (0..200)
      .map(|i| format!("<{i:04}-{}@jsr.io>", "x".repeat(20)))
      .collect();
    let header = references_header(&long);
    assert!(header.len() <= MAX_HEADER_VALUE_BYTES);
    let ids: Vec<&str> = header.split(' ').collect();
    assert_eq!(ids.first().copied(), Some(long[0].as_str()));
    assert_eq!(ids.last().copied(), Some(long[199].as_str()));
    assert_eq!(ids[1], long[200 - (ids.len() - 1)]);
  }
}
