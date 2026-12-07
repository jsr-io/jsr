// Copyright 2024 the JSR authors. All rights reserved. MIT license.
mod database;
#[cfg(any(test, feature = "testing"))]
mod ephemeral_database;
mod migrate;
mod query;
pub(crate) mod sql_fragments;
#[cfg(test)]
mod tests;
#[cfg(not(target_arch = "wasm32"))]
mod tls;

pub use database::*;
#[cfg(any(test, feature = "testing"))]
pub use ephemeral_database::EphemeralDatabase;
pub use query::Error as DbError;

pub fn error_without_details(err: &anyhow::Error) -> String {
  let mut parts = Vec::new();
  for err in err.chain() {
    let db_err = err.downcast_ref::<DbError>().or_else(|| {
      match err.downcast_ref::<migrate::MigrateError>() {
        Some(migrate::MigrateError::Database(err)) => Some(err),
        _ => None,
      }
    });
    if let Some(db_err) = db_err {
      parts.push(db_err.without_details());
      break;
    }
    parts.push(err.to_string());
  }
  parts.join(": ")
}
