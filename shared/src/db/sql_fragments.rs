// Copyright 2024 the JSR authors. All rights reserved. MIT license.

//! SQL fragments shared between queries, and the [`FromRow`] mappers for the
//! columns they select.
//!
//! An unprefixed fragment (`USER_SELECT_FULL`) selects a model's columns under
//! their own names, a `_JOINED` fragment selects them under a prefix
//! (`user_id`, `user_name`, ...) so they can sit next to another model's
//! columns in a join. The model's mapper reads both: [`FromRow::from_row`] for
//! the former, [`FromRow::from_row_prefixed`] for the latter. A mapper has to
//! stay in sync with every fragment selecting its model.

use super::query::Columns;
use super::query::FromRow;
use super::query::Result;
use crate::models::*;

pub const USER_SELECT_FULL: &str = r#"id, name, email, avatar_url, updated_at, created_at, github_id, gitlab_id, is_blocked, is_staff, deletion_hold, scope_limit,
(SELECT COUNT(created_at) FROM scope_invites WHERE target_user_id = id) as "invite_count",
(SELECT COUNT(created_at) FROM scopes WHERE creator = id) as "scope_usage",
(CASE WHEN users.is_staff THEN (
  SELECT COUNT(tickets.created_at) FROM tickets WHERE tickets.status NOT IN ('closed', 'spam') AND (
    SELECT tm.direction FROM ticket_messages as tm WHERE tm.ticket_id = tickets.id AND NOT tm.internal ORDER BY tm.created_at DESC LIMIT 1
  ) = 'inbound'
) ELSE (
  SELECT COUNT(tickets.created_at) FROM tickets WHERE tickets.creator = users.id AND tickets.status NOT IN ('closed', 'spam') AND (
    SELECT tm.direction FROM ticket_messages as tm WHERE tm.ticket_id = tickets.id AND NOT tm.internal ORDER BY tm.created_at DESC LIMIT 1
  ) = 'outbound'
) END) as "newer_ticket_messages_count" "#;

pub const SCOPE_SELECT: &str = r#"scope, description, creator, package_limit, new_package_per_week_limit, publish_attempts_per_week_limit, verify_oidc_actor, require_publishing_from_ci, updated_at, created_at"#;

pub const PACKAGE_SELECT: &str = r#"scope, name, description, github_repository_id, runtime_compat, readme_source::text AS readme_source, when_featured, is_archived, updated_at, created_at"#;

pub const PACKAGE_SELECT_JOINED: &str = r#"packages.scope "package_scope", packages.name "package_name", packages.description "package_description", packages.github_repository_id "package_github_repository_id", packages.runtime_compat "package_runtime_compat", packages.readme_source::text "package_readme_source", packages.when_featured "package_when_featured", packages.is_archived "package_is_archived", packages.updated_at "package_updated_at", packages.created_at "package_created_at",
(SELECT COUNT(created_at) FROM package_versions WHERE scope = packages.scope AND name = packages.name) as "package_version_count",
(SELECT version FROM package_versions WHERE scope = packages.scope AND name = packages.name AND version NOT LIKE '%-%' AND is_yanked = false ORDER BY version DESC LIMIT 1) as "package_latest_version",
(SELECT meta FROM package_versions WHERE scope = packages.scope AND name = packages.name AND version NOT LIKE '%-%' AND is_yanked = false ORDER BY version DESC LIMIT 1) as "package_version_meta""#;

// Base package columns without version aggregates (for use with lateral joins in list queries)
pub const PACKAGE_BASE_SELECT_JOINED: &str = r#"packages.scope "package_scope", packages.name "package_name", packages.description "package_description", packages.github_repository_id "package_github_repository_id", packages.runtime_compat "package_runtime_compat", packages.readme_source::text "package_readme_source", packages.when_featured "package_when_featured", packages.is_archived "package_is_archived", packages.updated_at "package_updated_at", packages.created_at "package_created_at""#;

// Version aggregate columns from lateral join aliases (SELECT clause)
pub const PACKAGE_VERSION_AGG_SELECT: &str = r#"COALESCE(pv_count.cnt, 0) as "package_version_count", pv_latest.version as "package_latest_version", pv_latest.meta as "package_version_meta""#;

// Lateral joins replacing correlated subqueries — combines latest version + meta into a single lookup
pub const PACKAGE_VERSION_LATERAL_JOINS: &str = r#"LEFT JOIN LATERAL (SELECT COUNT(*) as cnt FROM package_versions WHERE scope = packages.scope AND name = packages.name) pv_count ON true LEFT JOIN LATERAL (SELECT version, meta FROM package_versions WHERE scope = packages.scope AND name = packages.name AND version NOT LIKE '%-%' AND is_yanked = false ORDER BY version DESC LIMIT 1) pv_latest ON true"#;

pub const GITHUB_REPOSITORY_SELECT_JOINED: &str = r#"github_repositories.id "github_repository_id", github_repositories.owner "github_repository_owner", github_repositories.name "github_repository_name", github_repositories.updated_at "github_repository_updated_at", github_repositories.created_at "github_repository_created_at""#;

pub const SCOPE_SELECT_JOINED: &str = r#"scopes.scope as "scope_scope", scopes.description as "scope_description", scopes.creator as "scope_creator", scopes.package_limit as "scope_package_limit", scopes.new_package_per_week_limit as "scope_new_package_per_week_limit", scopes.publish_attempts_per_week_limit as "scope_publish_attempts_per_week_limit", scopes.verify_oidc_actor as "scope_verify_oidc_actor", scopes.require_publishing_from_ci as "scope_require_publishing_from_ci", scopes.updated_at as "scope_updated_at", scopes.created_at as "scope_created_at""#;

pub const SCOPE_USAGE_SELECT: &str = r#"(SELECT COUNT(created_at) FROM packages WHERE packages.scope = scopes.scope) AS "usage_package",
(SELECT COUNT(created_at) FROM packages WHERE packages.scope = scopes.scope AND created_at > now() - '1 week'::interval) AS "usage_new_package_per_week",
(SELECT COUNT(created_at) FROM publishing_tasks WHERE publishing_tasks.package_scope = scopes.scope AND created_at > now() - '1 week'::interval) AS "usage_publish_attempts_per_week""#;

pub const PACKAGE_VERSION_SELECT: &str = r#"scope, name, version, user_id, readme_path, exports, is_yanked, uses_npm, meta, updated_at, created_at, rekor_log_id, license"#;

pub const NEWER_VERSIONS_COUNT_SUBQUERY: &str = r#"(SELECT COUNT(*)
        FROM package_versions AS pv
        WHERE pv.scope = package_versions.scope
        AND pv.name = package_versions.name
        AND pv.version > package_versions.version
        AND pv.version NOT LIKE '%-%'
        AND pv.is_yanked = false) as "newer_versions_count""#;

pub const PACKAGE_VERSION_SELECT_JOINED: &str = r#"package_versions.scope as "package_version_scope", package_versions.name as "package_version_name", package_versions.version as "package_version_version", package_versions.user_id as "package_version_user_id", package_versions.readme_path as "package_version_readme_path", package_versions.exports as "package_version_exports", package_versions.is_yanked as "package_version_is_yanked", package_versions.uses_npm as "package_version_uses_npm", package_versions.meta as "package_version_meta", package_versions.updated_at as "package_version_updated_at", package_versions.created_at as "package_version_created_at", package_versions.rekor_log_id as "package_version_rekor_log_id", package_versions.license as "package_version_license""#;

pub const USER_PUBLIC_SELECT_JOINED: &str = r#"users.id as "user_id", users.name as "user_name", users.avatar_url as "user_avatar_url", users.github_id as "user_github_id", users.gitlab_id as "user_gitlab_id", users.updated_at as "user_updated_at", users.created_at as "user_created_at""#;

pub const SCOPE_MEMBER_SELECT: &str =
  r#"scope, user_id, is_admin, updated_at, created_at"#;

pub const SCOPE_INVITE_SELECT: &str =
  r#"scope, target_user_id, requesting_user_id, updated_at, created_at"#;

pub const TOKEN_SELECT: &str = r#"id, hash, user_id, type::text AS type, description, expires_at, permissions, updated_at, created_at"#;

pub const WEBHOOK_ENDPOINT_SELECT: &str = r#"id, scope, package, url, description, secret, events::text[] AS events, payload_format::text AS payload_format, is_active, updated_at, created_at"#;

pub const WEBHOOK_DELIVERY_SELECT: &str = r#"webhook_deliveries.id, webhook_deliveries.endpoint_id, webhook_deliveries.event_id, webhook_deliveries.status::text AS status, webhook_deliveries.attempts, webhook_deliveries.request_headers, webhook_deliveries.request_body, webhook_deliveries.response_http_code, webhook_deliveries.response_headers, webhook_deliveries.response_body, webhook_deliveries.error, webhook_deliveries.updated_at, webhook_deliveries.created_at, webhook_events.event::text AS event"#;

pub const PUBLISHING_TASK_SELECT: &str = r#"id, status::text AS status, error, user_id, package_scope, package_name, package_version, config_file, created_at, updated_at"#;

pub const OAUTH_STATE_SELECT: &str = "csrf_token, pkce_code_verifier, redirect_url, user_id, updated_at, created_at";

pub const AUTHORIZATION_SELECT: &str = r#"exchange_token, code, challenge, permissions, approved, user_id, expires_at, created_at, updated_at"#;

pub const GITHUB_IDENTITY_SELECT: &str = "github_id, access_token, access_token_expires_at, refresh_token, refresh_token_expires_at, updated_at, created_at";

pub const PACKAGE_FILE_SELECT: &str =
  r#"scope, name, version, path, size, checksum, updated_at, created_at"#;

pub const NPM_TARBALL_SELECT: &str = r#"scope, name, version, revision, sha1, sha512, size, updated_at, created_at"#;

pub const PACKAGE_VERSION_DEPENDENCY_SELECT: &str = r#"package_scope, package_name, package_version, dependency_kind::text AS dependency_kind, dependency_name, dependency_constraint, dependency_path, dependency_fallback_url, updated_at, created_at"#;

pub const PUBLISHING_TASK_SELECT_JOINED: &str = r#"publishing_tasks.id as "task_id", publishing_tasks.status::text as "task_status", publishing_tasks.error as "task_error", publishing_tasks.user_id as "task_user_id", publishing_tasks.package_scope as "task_package_scope", publishing_tasks.package_name as "task_package_name", publishing_tasks.package_version as "task_package_version", publishing_tasks.config_file as "task_config_file", publishing_tasks.created_at as "task_created_at", publishing_tasks.updated_at as "task_updated_at""#;

pub const SCOPE_INVITE_SELECT_JOINED: &str = r#"scope_invites.scope as "scope_invite_scope", scope_invites.target_user_id as "scope_invite_target_user_id", scope_invites.requesting_user_id as "scope_invite_requesting_user_id", scope_invites.updated_at as "scope_invite_updated_at", scope_invites.created_at as "scope_invite_created_at",
        target_user.id as "target_user_id", target_user.name as "target_user_name", target_user.avatar_url as "target_user_avatar_url", target_user.github_id as "target_user_github_id", target_user.gitlab_id as "target_user_gitlab_id", target_user.updated_at as "target_user_updated_at", target_user.created_at as "target_user_created_at",
        requesting_user.id as "requesting_user_id", requesting_user.name as "requesting_user_name", requesting_user.avatar_url as "requesting_user_avatar_url", requesting_user.github_id as "requesting_user_github_id", requesting_user.gitlab_id as "requesting_user_gitlab_id", requesting_user.updated_at as "requesting_user_updated_at", requesting_user.created_at as "requesting_user_created_at""#;

pub const SCOPE_MEMBER_SELECT_JOINED: &str = r#"scope_members.scope as "scope_member_scope", scope_members.user_id as "scope_member_user_id", scope_members.is_admin as "scope_member_is_admin", scope_members.updated_at as "scope_member_updated_at", scope_members.created_at as "scope_member_created_at""#;

pub const TICKET_SELECT_JOINED: &str = r#"tickets.id as "ticket_id", tickets.ticket_number as "ticket_ticket_number", tickets.kind::text as "ticket_kind", tickets.creator as "ticket_creator", tickets.reporter_email as "ticket_reporter_email", tickets.reporter_name as "ticket_reporter_name", tickets.subject as "ticket_subject", tickets.claim_token as "ticket_claim_token", tickets.meta as "ticket_meta", tickets.status::text as "ticket_status", tickets.closed_at as "ticket_closed_at", tickets.updated_at as "ticket_updated_at", tickets.created_at as "ticket_created_at""#;

// Full user columns for a LEFT JOIN: every column is nullable, so it works
// wherever the joined user is optional — such as a support ticket opened by
// email that nobody has claimed yet.
pub const USER_SELECT_FULL_JOINED: &str = r#"users.id as "user_id", users.name as "user_name", users.email as "user_email", users.avatar_url as "user_avatar_url", users.github_id as "user_github_id", users.gitlab_id as "user_gitlab_id", users.is_blocked as "user_is_blocked", users.is_staff as "user_is_staff", users.deletion_hold as "user_deletion_hold", users.scope_limit as "user_scope_limit", users.updated_at as "user_updated_at", users.created_at as "user_created_at",
(SELECT COUNT(scope_invites.created_at) FROM scope_invites WHERE scope_invites.target_user_id = users.id) as "user_invite_count",
(SELECT COUNT(scopes.created_at) FROM scopes WHERE scopes.creator = users.id) as "user_scope_usage",
(CASE WHEN users.is_staff THEN (
  SELECT COUNT(tickets.created_at) FROM tickets WHERE tickets.status NOT IN ('closed', 'spam') AND (
    SELECT tm.direction FROM ticket_messages as tm WHERE tm.ticket_id = tickets.id AND NOT tm.internal ORDER BY tm.created_at DESC LIMIT 1
  ) = 'inbound'
) ELSE (
  SELECT COUNT(tickets.created_at) FROM tickets WHERE tickets.creator = users.id AND tickets.status NOT IN ('closed', 'spam') AND (
    SELECT tm.direction FROM ticket_messages as tm WHERE tm.ticket_id = tickets.id AND NOT tm.internal ORDER BY tm.created_at DESC LIMIT 1
  ) = 'outbound'
) END) as "user_newer_ticket_messages_count""#;

pub const TICKET_MESSAGE_SELECT_JOINED: &str = r#"ticket_messages.id as "message_id", ticket_messages.ticket_id as "message_ticket_id", ticket_messages.author as "message_author", ticket_messages.author_email as "message_author_email", ticket_messages.author_name as "message_author_name", ticket_messages.author_email_verified as "message_author_email_verified", ticket_messages.direction::text as "message_direction", ticket_messages.email_message_id as "message_email_message_id", ticket_messages.internal as "message_internal", ticket_messages.message as "message_message", ticket_messages.updated_at as "message_updated_at", ticket_messages.created_at as "message_created_at""#;

pub const AUDIT_LOG_SELECT_JOINED: &str = r#"audit_logs.actor_id as "audit_log_actor_id", audit_logs.is_sudo as "audit_log_is_sudo", audit_logs.action as "audit_log_action", audit_logs.meta as "audit_log_meta", audit_logs.created_at as "audit_log_created_at""#;

/// Implements [`FromRow`] for a model whose fields are all read from the
/// column of the same name.
macro_rules! from_row {
  ($ty:ident { $($field:ident $(: $column:literal)?),* $(,)? }) => {
    impl FromRow for $ty {
      fn from_columns(c: Columns<'_>) -> Result<Self> {
        Ok(Self {
          $($field: c.get(from_row!(@column $field $($column)?))?,)*
        })
      }
    }
  };
  (@column $field:ident $column:literal) => { $column };
  (@column $field:ident) => { stringify!($field) };
}

from_row!(User {
  id,
  name,
  email,
  avatar_url,
  updated_at,
  created_at,
  github_id,
  gitlab_id,
  is_blocked,
  is_staff,
  deletion_hold,
  scope_usage,
  scope_limit,
  invite_count,
  newer_ticket_messages_count,
});

from_row!(UserPublic {
  id,
  name,
  avatar_url,
  github_id,
  gitlab_id,
  updated_at,
  created_at,
});

from_row!(Scope {
  scope,
  description,
  creator,
  package_limit,
  new_package_per_week_limit,
  publish_attempts_per_week_limit,
  verify_oidc_actor,
  require_publishing_from_ci,
  updated_at,
  created_at,
});

impl FromRow for ScopeUsage {
  fn from_columns(c: Columns<'_>) -> Result<Self> {
    let count = |column| -> Result<i32> {
      Ok(c.get::<i64>(column)?.try_into().unwrap_or(i32::MAX))
    };
    Ok(Self {
      package: count("package")?,
      new_package_per_week: count("new_package_per_week")?,
      publish_attempts_per_week: count("publish_attempts_per_week")?,
    })
  }
}

from_row!(Package {
  scope,
  name,
  description,
  github_repository_id,
  runtime_compat,
  updated_at,
  created_at,
  version_count,
  latest_version,
  when_featured,
  is_archived,
  readme_source,
});

from_row!(GithubRepository {
  id,
  owner,
  name,
  updated_at,
  created_at,
});

from_row!(PackageVersion {
  scope,
  name,
  version,
  user_id,
  exports,
  is_yanked,
  readme_path,
  uses_npm,
  meta,
  rekor_log_id,
  license,
  updated_at,
  created_at,
});

from_row!(PackageVersionWithNewerVersionsCount {
  scope,
  name,
  version,
  user_id,
  exports,
  is_yanked,
  readme_path,
  uses_npm,
  newer_versions_count,
  meta,
  rekor_log_id,
  license,
  updated_at,
  created_at,
});

from_row!(ScopeMember {
  scope,
  user_id,
  is_admin,
  updated_at,
  created_at,
});

from_row!(ScopeInvite {
  scope,
  target_user_id,
  requesting_user_id,
  updated_at,
  created_at,
});

from_row!(Token {
  id,
  hash,
  user_id,
  r#type: "type",
  description,
  expires_at,
  permissions,
  updated_at,
  created_at,
});

from_row!(PublishingTask {
  id,
  status,
  error,
  package_scope,
  package_name,
  package_version,
  config_file,
  user_id,
  created_at,
  updated_at,
});

from_row!(OauthState {
  csrf_token,
  pkce_code_verifier,
  redirect_url,
  user_id,
  updated_at,
  created_at,
});

from_row!(Authorization {
  exchange_token,
  code,
  challenge,
  permissions,
  approved,
  user_id,
  expires_at,
  updated_at,
  created_at,
});

from_row!(GithubIdentity {
  github_id,
  access_token,
  access_token_expires_at,
  refresh_token,
  refresh_token_expires_at,
  updated_at,
  created_at,
});

from_row!(PackageFile {
  scope,
  name,
  version,
  path,
  size,
  checksum,
  updated_at,
  created_at,
});

from_row!(NpmTarball {
  scope,
  name,
  version,
  revision,
  sha1,
  sha512,
  size,
  updated_at,
  created_at,
});

from_row!(PackageVersionDependency {
  package_scope,
  package_name,
  package_version,
  dependency_kind,
  dependency_name,
  dependency_constraint,
  dependency_path,
  dependency_fallback_url,
  updated_at,
  created_at,
});

from_row!(Ticket {
  id,
  ticket_number,
  kind,
  creator,
  reporter_email,
  reporter_name,
  subject,
  claim_token,
  meta,
  status,
  closed_at,
  updated_at,
  created_at,
});

from_row!(TicketMessage {
  id,
  ticket_id,
  author,
  author_email,
  author_name,
  author_email_verified,
  direction,
  email_message_id,
  internal,
  message,
  updated_at,
  created_at,
});

from_row!(AuditLog {
  actor_id,
  is_sudo,
  action,
  meta,
  created_at,
});

from_row!(GitlabIdentity {
  gitlab_id,
  access_token,
  access_token_expires_at,
  refresh_token,
  updated_at,
  created_at,
});

from_row!(PackageVersionForMetadata {
  version,
  is_yanked,
  created_at,
});

from_row!(PackageVersionForNpmVersionManifest {
  version,
  is_yanked,
  created_at,
  npm_tarball_revision,
  npm_tarball_sha1,
  npm_tarball_sha512,
});

from_row!(Dependent {
  scope,
  name,
  versions,
  total_versions,
});

from_row!(DownloadDataPoint {
  time_bucket,
  kind,
  count,
});

from_row!(VersionDownloadDataPoint {
  time_bucket,
  version,
  kind,
  count,
});

from_row!(StatsPackage {
  scope,
  name,
  description,
});

from_row!(StatsPackageVersion {
  scope,
  name,
  version,
  description,
});

from_row!(TicketAttachment {
  id,
  message_id,
  filename,
  content_type,
  size_bytes,
  storage_key,
  created_at,
});

from_row!(EmailDelivery {
  id,
  to_address,
  subject,
  body_text,
  body_html,
  message_id,
  in_reply_to,
  reference_ids,
  attempts,
  sent_at,
  abandoned_at,
  last_error,
  updated_at,
  created_at,
});

from_row!(WebhookEndpoint {
  id,
  scope,
  package,
  url,
  description,
  secret,
  events,
  payload_format,
  is_active,
  updated_at,
  created_at,
});

from_row!(WebhookDelivery {
  id,
  endpoint_id,
  event_id,
  status,
  attempts,
  request_headers,
  request_body,
  response_http_code,
  response_headers,
  response_body,
  error,
  updated_at,
  created_at,
});

from_row!(WebhookDeliverySummary {
  id,
  status,
  attempts,
  event,
  response_http_code,
  updated_at,
  created_at,
});
