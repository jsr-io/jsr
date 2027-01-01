// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use std::borrow::Cow;
use std::sync::OnceLock;

use handlebars::Handlebars;
use serde::Serialize;

use crate::ids::ScopeName;

use super::Email;
use super::EmailContent;

const BASE_TXT: &str = "base.txt";
const BASE_HTML: &str = "base.html";
const SCOPE_INVITE_TXT: &str = "scope_invite.txt";
const SCOPE_INVITE_HTML: &str = "scope_invite.html";
const PERSONAL_ACCESS_TOKEN_TXT: &str = "personal_access_token.txt";
const PERSONAL_ACCESS_TOKEN_HTML: &str = "personal_access_token.html";
const SUPPORT_TICKET_CREATED_TXT: &str = "support_ticket_created.txt";
const SUPPORT_TICKET_CREATED_HTML: &str = "support_ticket_created.html";
const SUPPORT_TICKET_MESSAGE_TXT: &str = "support_ticket_message.txt";
const SUPPORT_TICKET_MESSAGE_HTML: &str = "support_ticket_message.html";
const SUPPORT_TICKET_AUTO_REPLY_TXT: &str = "support_ticket_auto_reply.txt";
const SUPPORT_TICKET_AUTO_REPLY_HTML: &str = "support_ticket_auto_reply.html";
const SUPPORT_TICKET_OUTREACH_TXT: &str = "support_ticket_outreach.txt";
const SUPPORT_TICKET_OUTREACH_HTML: &str = "support_ticket_outreach.html";
const PACKAGE_PUBLISHED_TXT: &str = "package_published.txt";
const PACKAGE_PUBLISHED_HTML: &str = "package_published.html";
const PUBLISH_APPROVAL_REQUESTED_TXT: &str = "publish_approval_requested.txt";
const PUBLISH_APPROVAL_REQUESTED_HTML: &str = "publish_approval_requested.html";
const PUBLISH_DECIDED_TXT: &str = "publish_decided.txt";
const PUBLISH_DECIDED_HTML: &str = "publish_decided.html";

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum EmailArgs<'a> {
  ScopeInvite {
    name: Cow<'a, str>,
    inviter_name: Cow<'a, str>,
    scope: Cow<'a, ScopeName>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  PersonalAccessToken {
    token_description: Cow<'a, str>,
    token_permissions: Cow<'a, str>,
    token_expiry: Cow<'a, str>,
    name: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  SupportTicketCreated {
    name: Cow<'a, str>,
    ticket_id: Cow<'a, str>,
    ticket_number: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  SupportTicketMessage {
    name: Cow<'a, str>,
    ticket_id: Cow<'a, str>,
    ticket_number: Cow<'a, str>,
    /// The ticket's own subject, for a ticket opened by email or by staff
    /// outreach. `None` for a web-opened ticket, which has none.
    subject: Option<Cow<'a, str>>,
    content: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  /// Sent back to whoever emailed support, acknowledging that their mail opened
  /// a ticket and handing them the link that binds it to an account.
  SupportTicketAutoReply {
    /// The display name from the sender's `From` header, if it had one.
    name: Option<Cow<'a, str>>,
    ticket_number: Cow<'a, str>,
    original_subject: Cow<'a, str>,
    claim_url: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  /// Sent to a user when staff open a ticket addressed to them. Unlike the
  /// other ticket emails it is not a reply to anything, so it introduces the
  /// conversation rather than announcing a new message on it.
  SupportTicketOutreach {
    name: Cow<'a, str>,
    ticket_id: Cow<'a, str>,
    ticket_number: Cow<'a, str>,
    subject: Cow<'a, str>,
    content: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  PackagePublished {
    name: Cow<'a, str>,
    scope: Cow<'a, ScopeName>,
    package: Cow<'a, str>,
    version: Cow<'a, str>,
    publisher: Option<Cow<'a, str>>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  PublishApprovalRequested {
    name: Cow<'a, str>,
    scope: Cow<'a, ScopeName>,
    package: Cow<'a, str>,
    version: Cow<'a, str>,
    publisher: Option<Cow<'a, str>>,
    task_id: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
  PublishDecided {
    name: Cow<'a, str>,
    scope: Cow<'a, ScopeName>,
    package: Cow<'a, str>,
    version: Cow<'a, str>,
    approved: bool,
    decided_by: Option<Cow<'a, str>>,
    task_id: Cow<'a, str>,
    registry_url: Cow<'a, str>,
    registry_name: Cow<'a, str>,
    support_email: Cow<'a, str>,
  },
}

impl EmailArgs<'_> {
  fn text_template_filename(&self) -> &'static str {
    match self {
      EmailArgs::ScopeInvite { .. } => SCOPE_INVITE_TXT,
      EmailArgs::PersonalAccessToken { .. } => PERSONAL_ACCESS_TOKEN_TXT,
      EmailArgs::SupportTicketCreated { .. } => SUPPORT_TICKET_CREATED_TXT,
      EmailArgs::SupportTicketMessage { .. } => SUPPORT_TICKET_MESSAGE_TXT,
      EmailArgs::SupportTicketAutoReply { .. } => SUPPORT_TICKET_AUTO_REPLY_TXT,
      EmailArgs::SupportTicketOutreach { .. } => SUPPORT_TICKET_OUTREACH_TXT,
      EmailArgs::PackagePublished { .. } => PACKAGE_PUBLISHED_TXT,
      EmailArgs::PublishApprovalRequested { .. } => {
        PUBLISH_APPROVAL_REQUESTED_TXT
      }
      EmailArgs::PublishDecided { .. } => PUBLISH_DECIDED_TXT,
    }
  }

  fn html_template_filename(&self) -> &'static str {
    match self {
      EmailArgs::ScopeInvite { .. } => SCOPE_INVITE_HTML,
      EmailArgs::PersonalAccessToken { .. } => PERSONAL_ACCESS_TOKEN_HTML,
      EmailArgs::SupportTicketCreated { .. } => SUPPORT_TICKET_CREATED_HTML,
      EmailArgs::SupportTicketMessage { .. } => SUPPORT_TICKET_MESSAGE_HTML,
      EmailArgs::SupportTicketAutoReply { .. } => {
        SUPPORT_TICKET_AUTO_REPLY_HTML
      }
      EmailArgs::SupportTicketOutreach { .. } => SUPPORT_TICKET_OUTREACH_HTML,
      EmailArgs::PackagePublished { .. } => PACKAGE_PUBLISHED_HTML,
      EmailArgs::PublishApprovalRequested { .. } => {
        PUBLISH_APPROVAL_REQUESTED_HTML
      }
      EmailArgs::PublishDecided { .. } => PUBLISH_DECIDED_HTML,
    }
  }
}

impl Email for EmailArgs<'_> {
  fn auto_submitted(&self) -> Option<&'static str> {
    match self {
      EmailArgs::SupportTicketAutoReply { .. } => Some("auto-replied"),
      _ => None,
    }
  }

  fn subject(&self) -> String {
    match self {
      EmailArgs::ScopeInvite {
        scope,
        registry_name,
        ..
      } => {
        format!("You've been invited to @{scope} on {registry_name}")
      }
      EmailArgs::PersonalAccessToken { registry_name, .. } => {
        format!("A new personal access token was created on {registry_name}")
      }
      // The ticket number goes in the subject of every ticket email so that a
      // reply which arrives with no usable threading headers can still be
      // matched back to its ticket. See `api/src/inbound_email.rs`.
      EmailArgs::SupportTicketCreated { ticket_number, .. }
      | EmailArgs::SupportTicketMessage {
        ticket_number,
        subject: None,
        ..
      } => {
        format!("[{ticket_number}] Support request")
      }
      // Replies keep the subject the conversation started under, so the
      // exchange reads as one thread in the recipient's mail client.
      EmailArgs::SupportTicketMessage {
        ticket_number,
        subject: Some(subject),
        ..
      }
      | EmailArgs::SupportTicketAutoReply {
        ticket_number,
        original_subject: subject,
        ..
      } => {
        format!("[{ticket_number}] Re: {}", strip_reply_prefixes(subject))
      }
      EmailArgs::SupportTicketOutreach {
        ticket_number,
        subject,
        ..
      } => {
        format!("[{ticket_number}] {}", subject.trim())
      }
      EmailArgs::PackagePublished {
        scope,
        package,
        version,
        registry_name,
        ..
      } => {
        format!("@{scope}/{package}@{version} was published on {registry_name}")
      }
      EmailArgs::PublishApprovalRequested {
        scope,
        package,
        version,
        ..
      } => {
        format!("@{scope}/{package}@{version} is awaiting your approval")
      }
      EmailArgs::PublishDecided {
        scope,
        package,
        version,
        approved,
        ..
      } => {
        let decision = if *approved { "approved" } else { "rejected" };
        format!("@{scope}/{package}@{version} was {decision}")
      }
    }
  }

  fn render(&self) -> Result<EmailContent, anyhow::Error> {
    static TEMPLATE_ENGINE: OnceLock<Handlebars<'static>> = OnceLock::new();
    let hbs = TEMPLATE_ENGINE.get_or_init(|| init_handlebars().unwrap());
    Ok(EmailContent {
      text: hbs.render(self.text_template_filename(), self)?,
      html: hbs.render(self.html_template_filename(), self)?,
    })
  }
}

/// Strips any leading `Re:` prefixes (in any case) so that replying to a
/// reply doesn't stack them up.
fn strip_reply_prefixes(subject: &str) -> &str {
  let mut subject = subject.trim();
  while let Some(prefix) = subject.get(..3)
    && prefix.eq_ignore_ascii_case("re:")
  {
    subject = subject[3..].trim_start();
  }
  subject
}

fn init_handlebars()
-> Result<Handlebars<'static>, Box<handlebars::TemplateError>> {
  let mut t: Handlebars<'static> = Handlebars::new();

  t.register_template_string(
    BASE_TXT,
    include_str!("./templates/base.txt.hbs"),
  )?;
  t.register_template_string(
    BASE_HTML,
    include_str!("./templates/base.html.hbs"),
  )?;
  t.register_template_string(
    SCOPE_INVITE_TXT,
    include_str!("./templates/scope_invite.txt.hbs"),
  )?;
  t.register_template_string(
    SCOPE_INVITE_HTML,
    include_str!("./templates/scope_invite.html.hbs"),
  )?;
  t.register_template_string(
    PERSONAL_ACCESS_TOKEN_TXT,
    include_str!("./templates/personal_access_token.txt.hbs"),
  )?;
  t.register_template_string(
    PERSONAL_ACCESS_TOKEN_HTML,
    include_str!("./templates/personal_access_token.html.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_CREATED_TXT,
    include_str!("./templates/support_ticket_created.txt.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_CREATED_HTML,
    include_str!("./templates/support_ticket_created.html.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_MESSAGE_TXT,
    include_str!("./templates/support_ticket_message.txt.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_MESSAGE_HTML,
    include_str!("./templates/support_ticket_message.html.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_AUTO_REPLY_TXT,
    include_str!("./templates/support_ticket_auto_reply.txt.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_AUTO_REPLY_HTML,
    include_str!("./templates/support_ticket_auto_reply.html.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_OUTREACH_TXT,
    include_str!("./templates/support_ticket_outreach.txt.hbs"),
  )?;
  t.register_template_string(
    SUPPORT_TICKET_OUTREACH_HTML,
    include_str!("./templates/support_ticket_outreach.html.hbs"),
  )?;
  t.register_template_string(
    PACKAGE_PUBLISHED_TXT,
    include_str!("./templates/package_published.txt.hbs"),
  )?;
  t.register_template_string(
    PACKAGE_PUBLISHED_HTML,
    include_str!("./templates/package_published.html.hbs"),
  )?;
  t.register_template_string(
    PUBLISH_APPROVAL_REQUESTED_TXT,
    include_str!("./templates/publish_approval_requested.txt.hbs"),
  )?;
  t.register_template_string(
    PUBLISH_APPROVAL_REQUESTED_HTML,
    include_str!("./templates/publish_approval_requested.html.hbs"),
  )?;
  t.register_template_string(
    PUBLISH_DECIDED_TXT,
    include_str!("./templates/publish_decided.txt.hbs"),
  )?;
  t.register_template_string(
    PUBLISH_DECIDED_HTML,
    include_str!("./templates/publish_decided.html.hbs"),
  )?;

  t.set_strict_mode(true);

  Ok(t)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn message(subject: Option<&str>) -> EmailArgs<'_> {
    EmailArgs::SupportTicketMessage {
      name: Cow::Borrowed("Ada"),
      ticket_id: Cow::Borrowed("id"),
      ticket_number: Cow::Borrowed("TICKET-20261002-78109"),
      subject: subject.map(Cow::Borrowed),
      content: Cow::Borrowed("hi"),
      registry_url: Cow::Borrowed("https://jsr.io"),
      registry_name: Cow::Borrowed("JSR"),
      support_email: Cow::Borrowed("help@jsr.io"),
    }
  }

  #[test]
  fn ticket_message_subject_follows_the_thread() {
    assert_eq!(
      message(Some("Account deletion request")).subject(),
      "[TICKET-20261002-78109] Re: Account deletion request"
    );
    assert_eq!(
      message(Some("RE: re:Account deletion request")).subject(),
      "[TICKET-20261002-78109] Re: Account deletion request"
    );
    assert_eq!(
      message(None).subject(),
      "[TICKET-20261002-78109] Support request"
    );
  }

  #[test]
  fn package_published_renders() {
    let scope = ScopeName::try_from("std").unwrap();
    for publisher in [Some("Ada"), None] {
      let args = EmailArgs::PackagePublished {
        name: Cow::Borrowed("Grace"),
        scope: Cow::Borrowed(&scope),
        package: Cow::Borrowed("path"),
        version: Cow::Borrowed("1.2.3"),
        publisher: publisher.map(Cow::Borrowed),
        registry_url: Cow::Borrowed("https://jsr.io/"),
        registry_name: Cow::Borrowed("JSR"),
        support_email: Cow::Borrowed("help@jsr.io"),
      };
      assert_eq!(args.subject(), "@std/path@1.2.3 was published on JSR");
      let content = args.render().unwrap();
      assert!(content.text.contains("https://jsr.io/@std/path@1.2.3"));
      assert!(content.html.contains("https://jsr.io/account/settings"));
      assert_eq!(content.text.contains("by Ada"), publisher.is_some());
    }
  }

  #[test]
  fn publish_approval_emails_render() {
    let scope = ScopeName::try_from("std").unwrap();
    let args = EmailArgs::PublishApprovalRequested {
      name: Cow::Borrowed("Grace"),
      scope: Cow::Borrowed(&scope),
      package: Cow::Borrowed("path"),
      version: Cow::Borrowed("1.2.3"),
      publisher: None,
      task_id: Cow::Borrowed("abc"),
      registry_url: Cow::Borrowed("https://jsr.io/"),
      registry_name: Cow::Borrowed("JSR"),
      support_email: Cow::Borrowed("help@jsr.io"),
    };
    assert_eq!(args.subject(), "@std/path@1.2.3 is awaiting your approval");
    let content = args.render().unwrap();
    assert!(content.text.contains("https://jsr.io/status/abc"));
    assert!(content.html.contains("https://jsr.io/status/abc"));

    for approved in [true, false] {
      let args = EmailArgs::PublishDecided {
        name: Cow::Borrowed("Ada"),
        scope: Cow::Borrowed(&scope),
        package: Cow::Borrowed("path"),
        version: Cow::Borrowed("1.2.3"),
        approved,
        decided_by: Some(Cow::Borrowed("Grace")),
        task_id: Cow::Borrowed("abc"),
        registry_url: Cow::Borrowed("https://jsr.io/"),
        registry_name: Cow::Borrowed("JSR"),
        support_email: Cow::Borrowed("help@jsr.io"),
      };
      let content = args.render().unwrap();
      assert_eq!(
        content.text.contains("https://jsr.io/status/abc"),
        !approved
      );
      assert_eq!(
        content.text.contains("https://jsr.io/@std/path@1.2.3"),
        approved
      );
      assert_eq!(content.text.contains("rejected by Grace"), !approved);
    }
  }
}
