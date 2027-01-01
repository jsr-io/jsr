// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use crate::router::RequestExt;
use axum::body::Body;
use hyper::Request;
use uuid::Uuid;

use crate::api::ApiError;
use crate::external::oidc::OidcProviderKind;

use shared::db::Database;
use shared::ids::PackageName;
use shared::ids::ScopeName;
use shared::ids::Version;
use shared::models::PackagePublishPermission;
use shared::models::Permission;
use shared::models::Permissions;
use shared::models::Token;
use shared::models::TokenType;
use shared::models::User;

pub struct IamHandler<'s> {
  db: &'s Database,
  principal: Principal,
  permissions: Option<Permissions>,
  interactive: bool,
  sudo: bool,
}

impl<'s> IamHandler<'s> {
  pub fn is_anonymous(&self) -> bool {
    matches!(self.principal, Principal::Anonymous)
  }

  fn require_unrestricted(&self) -> Result<(), ApiError> {
    if self.permissions.is_some() {
      return Err(ApiError::MissingPermission);
    }
    Ok(())
  }

  pub async fn check_scope_write_access(
    &self,
    scope: &ScopeName,
  ) -> Result<(&User, bool), ApiError> {
    self.require_unrestricted()?;

    match &self.principal {
      Principal::User(user) => {
        if self.db.get_scope_member(scope, user.id).await?.is_some() {
          Ok((user, false))
        } else if user.is_staff && self.sudo {
          Ok((user, true))
        } else {
          Err(ApiError::ActorNotScopeMember)
        }
      }
      Principal::OidcCi { .. } => Err(ApiError::ActorNotAuthorized),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  /// checks if a user is a scope member of staff using sudo. if it's a staff using
  /// sudo, then the returned bool is true.
  pub async fn check_scope_admin_access(
    &self,
    scope: &ScopeName,
  ) -> Result<(&User, bool), ApiError> {
    self.require_unrestricted()?;

    match &self.principal {
      Principal::User(user) => {
        let err = if let Some(scope_member) =
          self.db.get_scope_member(scope, user.id).await?
        {
          if !scope_member.is_admin {
            Err(ApiError::ActorNotScopeAdmin)
          } else {
            Ok(())
          }
        } else {
          Err(ApiError::ActorNotScopeMember)
        };

        if let Err(err) = err {
          if user.is_staff && self.sudo {
            Ok((user, true))
          } else {
            Err(err)
          }
        } else {
          Ok((user, false))
        }
      }
      Principal::OidcCi { .. } => Err(ApiError::ActorNotAuthorized),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub async fn check_scope_member_delete_access(
    &self,
    scope: &ScopeName,
    member_id: Uuid,
  ) -> Result<(), ApiError> {
    self.require_unrestricted()?;

    match &self.principal {
      Principal::User(user) if user.is_staff && self.sudo => Ok(()),
      Principal::User(user) => {
        let scope_member = self
          .db
          .get_scope_member(scope, user.id)
          .await?
          .ok_or(ApiError::ActorNotScopeMember)?;
        if user.id != member_id && !scope_member.is_admin {
          return Err(ApiError::ActorNotScopeAdmin);
        }
        Ok(())
      }
      Principal::OidcCi { .. } => Err(ApiError::ActorNotAuthorized),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub async fn check_publish_access(
    &self,
    scope_: &ScopeName,
    package_: &PackageName,
    version_: &Version,
  ) -> Result<(PublishAccessRestriction, Option<Uuid>), ApiError> {
    let access_restriction = if let Some(permissions) = &self.permissions {
      let access_restriction =
        permissions
          .0
          .iter()
          .find_map(|permission| match permission {
            Permission::PackagePublish(PackagePublishPermission::Version {
              scope,
              package,
              version,
              tarball_hash,
            }) if scope == scope_
              && package == package_
              && version == version_ =>
            {
              Some(PublishAccessRestriction {
                tarball_hash: Some(tarball_hash.clone()),
              })
            }
            Permission::PackagePublish(PackagePublishPermission::Package {
              scope,
              package,
            }) if scope == scope_ && package == package_ => {
              Some(PublishAccessRestriction { tarball_hash: None })
            }
            Permission::PackagePublish(PackagePublishPermission::Scope {
              scope,
            }) if scope == scope_ => {
              Some(PublishAccessRestriction { tarball_hash: None })
            }
            _ => None,
          });
      access_restriction.ok_or(ApiError::MissingPermission)?
    } else {
      PublishAccessRestriction { tarball_hash: None }
    };
    match &self.principal {
      Principal::User(user) if user.is_staff && self.sudo => {
        Ok((access_restriction, Some(user.id)))
      }
      Principal::User(user) => {
        let scope = self
          .db
          .get_scope(scope_)
          .await?
          .ok_or(ApiError::ScopeNotFound)?;
        if scope.require_publishing_from_ci {
          return Err(ApiError::ScopeRequiresPublishingFromCI);
        }
        self
          .db
          .get_scope_member(scope_, user.id)
          .await?
          .ok_or(ApiError::ActorNotScopeMember)?;
        Ok((access_restriction, Some(user.id)))
      }
      Principal::OidcCi {
        provider,
        repository_external_id,
        user,
      } => {
        let scope = self
          .db
          .get_scope(scope_)
          .await?
          .ok_or(ApiError::ScopeNotFound)?;
        if scope.verify_oidc_actor {
          let user = user.as_ref().ok_or(ApiError::ActorNotScopeMember)?;
          self
            .db
            .get_scope_member(scope_, user.id)
            .await?
            .ok_or(ApiError::ActorNotScopeMember)?;
        }
        let (package, _, _) = self
          .db
          .get_package(scope_, package_)
          .await?
          .ok_or(ApiError::PackageNotFound)?;
        let expected_external_id = match provider {
          OidcProviderKind::GitHub => {
            package.github_repository_id.map(|id| id.to_string())
          }
        };
        if expected_external_id.as_deref()
          != Some(repository_external_id.as_str())
        {
          return Err(ApiError::ActorNotAuthorized);
        }
        Ok((access_restriction, user.as_ref().map(|user| user.id)))
      }
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub fn check_current_user_access(&self) -> Result<&User, ApiError> {
    self.require_unrestricted()?;
    match &self.principal {
      Principal::User(user) => Ok(user),
      Principal::OidcCi { .. } => Err(ApiError::ActorNotUser),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub fn check_authorization_approve_access(&self) -> Result<&User, ApiError> {
    self.require_unrestricted()?;
    match &self.principal {
      Principal::User(user) if self.interactive => Ok(user),
      Principal::User(_) => Err(ApiError::CredentialNotInteractive),
      Principal::OidcCi { .. } => Err(ApiError::ActorNotUser),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub fn check_interactive_user_access(&self) -> Result<&User, ApiError> {
    if self.permissions.is_some() {
      return Err(ApiError::MissingPermission);
    }
    match &self.principal {
      Principal::User(user) if self.interactive => Ok(user),
      Principal::User(_) => Err(ApiError::CredentialNotInteractive),
      Principal::OidcCi { .. } => Err(ApiError::ActorNotUser),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub fn check_admin_access(&self) -> Result<&User, ApiError> {
    self.require_unrestricted()?;
    match &self.principal {
      Principal::User(user) if user.is_staff => Ok(user),
      Principal::User(_) => Err(ApiError::ActorNotAuthorized),
      Principal::OidcCi { .. } => Err(ApiError::ActorNotAuthorized),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }
}

pub struct PublishAccessRestriction {
  pub tarball_hash: Option<String>,
}

#[derive(Clone)]
pub enum Principal {
  User(User),
  /// A CI workload that authenticated with an OIDC token. `provider`
  /// identifies the issuer; `repository_external_id` is the provider-native
  /// repo identifier (GitHub `repository_id`, GitLab `project_id`, ...)
  /// stringified for cross-provider compatibility.
  OidcCi {
    provider: OidcProviderKind,
    repository_external_id: String,
    user: Option<User>,
  },
  Anonymous,
}

#[derive(Clone)]
pub struct IamInfo {
  /// The principal that is authenticated for this request. This determines
  /// which resources the request is allowed to access, and what actions it is
  /// allowed to perform on those resources.
  pub principal: Principal,
  /// Permissions attached to the request, which limit the scope of the action
  /// that is allowed. Permissions never expand the scope beyond what the
  /// principal is allowed to do.
  pub permissions: Option<Permissions>,
  /// Whether the request comes from an interactive system (web portal), or via
  /// an automated system (GitHub Actions / cli with device token / personal
  /// access token).
  pub interactive: bool,
  /// Whether the request is being made with sudo privileges, which allows
  /// staff users to bypass some access restrictions.
  pub sudo: bool,
}

impl IamInfo {
  pub fn anonymous() -> Self {
    IamInfo {
      principal: Principal::Anonymous,
      permissions: None,
      interactive: false,
      sudo: false,
    }
  }
}

impl From<(Token, User, bool)> for IamInfo {
  fn from((token, user, sudo): (Token, User, bool)) -> Self {
    assert_eq!(token.user_id, user.id);
    IamInfo {
      principal: Principal::User(user),
      permissions: token.permissions,
      interactive: token.r#type == TokenType::Web,
      sudo,
    }
  }
}

pub trait ReqIamExt {
  fn iam(&'_ self) -> IamHandler<'_>;
}

impl ReqIamExt for Request<Body> {
  fn iam(&'_ self) -> IamHandler<'_> {
    let db = self.data().unwrap();
    let IamInfo {
      principal,
      permissions,
      interactive,
      sudo,
    } = self.context().unwrap();
    IamHandler {
      db,
      principal,
      permissions,
      interactive,
      sudo,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use shared::db::EphemeralDatabase;
  use shared::models::NewUser;

  #[tokio::test]
  async fn interactive_user_access() {
    let db = EphemeralDatabase::create().await;
    let user = db
      .insert_user(NewUser {
        name: "user",
        ..Default::default()
      })
      .await
      .unwrap();
    let handler = |principal: Principal,
                   permissions: Option<Permissions>,
                   interactive: bool| IamHandler {
      db: &db,
      principal,
      permissions,
      interactive,
      sudo: false,
    };

    assert!(
      handler(Principal::User(user.clone()), None, true)
        .check_interactive_user_access()
        .is_ok()
    );
    assert!(matches!(
      handler(Principal::User(user.clone()), None, false)
        .check_interactive_user_access(),
      Err(ApiError::CredentialNotInteractive)
    ));
    assert!(matches!(
      handler(
        Principal::User(user.clone()),
        Some(Permissions(vec![])),
        true
      )
      .check_interactive_user_access(),
      Err(ApiError::MissingPermission)
    ));
    assert!(matches!(
      handler(
        Principal::OidcCi {
          provider: OidcProviderKind::GitHub,
          repository_external_id: "1".to_string(),
          user: Some(user),
        },
        None,
        true
      )
      .check_interactive_user_access(),
      Err(ApiError::ActorNotUser)
    ));
  }
}
