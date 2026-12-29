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
use shared::models::PackageReadPermission;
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

  pub async fn check_scope_write_access(
    &self,
    scope: &ScopeName,
  ) -> Result<(&User, bool), ApiError> {
    if self.permissions.is_some() {
      // There is no specific permission that allows scope write access, so if
      // the permissions are restricted, this action is also restricted.
      return Err(ApiError::MissingPermission);
    }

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
    if self.permissions.is_some() {
      // There is no specific permission that allows scope admin access, so if
      // the permissions are restricted, this action is also restricted.
      return Err(ApiError::MissingPermission);
    }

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

  /// Returns true if the current user is a scope member (or staff using sudo).
  /// Returns false for anonymous users or non-members.
  pub async fn is_scope_member(&self, scope: &ScopeName) -> bool {
    match &self.principal {
      Principal::User(user) => {
        if user.is_staff && self.sudo {
          return true;
        }
        self
          .db
          .get_scope_member(scope, user.id)
          .await
          .ok()
          .flatten()
          .is_some()
      }
      Principal::OidcCi { .. } | Principal::Anonymous => false,
    }
  }

  /// Returns true if the current principal may read the private package
  /// `@scope/package`: a permission-restricted token must carry a matching
  /// `package/read` (or `package/publish` — the publish flow reads manifests
  /// back from the registry) permission, and the principal must be a scope
  /// member (or staff using sudo). Callers should mask a `false` as
  /// [`ApiError::PackageNotFound`] so private packages are indistinguishable
  /// from missing ones.
  pub async fn can_read_private_package(
    &self,
    scope: &ScopeName,
    package: &PackageName,
  ) -> bool {
    !self
      .readable_private_packages(scope, std::slice::from_ref(package))
      .await
      .is_empty()
  }

  pub async fn readable_private_packages(
    &self,
    scope: &ScopeName,
    packages: &[PackageName],
  ) -> Vec<PackageName> {
    let permitted = packages
      .iter()
      .filter(|package| self.permits_private_read(scope, package))
      .cloned()
      .collect::<Vec<_>>();
    if permitted.is_empty() {
      return permitted;
    }

    match &self.principal {
      Principal::User(_) => {
        if self.is_scope_member(scope).await {
          permitted
        } else {
          Vec::new()
        }
      }
      Principal::OidcCi {
        provider,
        repository_external_id,
        user,
      } => {
        if let Some(user) = user
          && let Ok(Some(_)) = self.db.get_scope_member(scope, user.id).await
        {
          return permitted;
        }
        let mut readable = Vec::new();
        for package in permitted {
          let Ok(Some((db_package, _, _))) =
            self.db.get_package(scope, &package).await
          else {
            continue;
          };
          let expected_external_id = match provider {
            OidcProviderKind::GitHub => {
              db_package.github_repository_id.map(|id| id.to_string())
            }
          };
          if expected_external_id.as_deref()
            == Some(repository_external_id.as_str())
          {
            readable.push(package);
          }
        }
        readable
      }
      Principal::Anonymous => Vec::new(),
    }
  }

  fn permits_private_read(
    &self,
    scope: &ScopeName,
    package: &PackageName,
  ) -> bool {
    let Some(permissions) = &self.permissions else {
      return true;
    };
    permissions.0.iter().any(|permission| match permission {
      Permission::PackageRead(read) => match read {
        PackageReadPermission::Package {
          scope: perm_scope,
          package: perm_package,
        } => perm_scope == scope && perm_package == package,
        PackageReadPermission::Scope { scope: perm_scope } => {
          perm_scope == scope
        }
        PackageReadPermission::Full {} => true,
      },
      Permission::PackagePublish(publish) => match publish {
        PackagePublishPermission::Version {
          scope: perm_scope,
          package: perm_package,
          ..
        }
        | PackagePublishPermission::Package {
          scope: perm_scope,
          package: perm_package,
        } => perm_scope == scope && perm_package == package,
        PackagePublishPermission::Scope { scope: perm_scope } => {
          perm_scope == scope
        }
        PackagePublishPermission::Full {} => true,
      },
    })
  }

  pub async fn check_scope_member_delete_access(
    &self,
    scope: &ScopeName,
    member_id: Uuid,
  ) -> Result<(), ApiError> {
    if self.permissions.is_some() {
      // There is no specific permission that allows scope admin access, so if
      // the permissions are restricted, this action is also restricted.
      return Err(ApiError::MissingPermission);
    }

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
            Permission::PackagePublish(PackagePublishPermission::Full {}) => {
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
    if self.permissions.is_some() {
      // There is no specific permission that allows access to current user, so
      // if the permissions are restricted, this action is also restricted.
      return Err(ApiError::MissingPermission);
    }
    match &self.principal {
      Principal::User(user) => Ok(user),
      Principal::OidcCi { .. } => Err(ApiError::ActorNotUser),
      Principal::Anonymous => Err(ApiError::MissingAuthentication),
    }
  }

  pub fn check_authorization_approve_access(&self) -> Result<&User, ApiError> {
    if self.permissions.is_some() {
      // There is no specific permission that allows authorization approve
      // access, so if the permissions are restricted, this action is also
      // restricted.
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
