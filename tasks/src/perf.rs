// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Instant;

use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;
use shared::ids::PackageName;
use shared::ids::PackagePath;
use shared::ids::ScopeDescription;
use shared::ids::ScopeName;
use shared::ids::Version;
use shared::models::PublishingTaskStatus;
use shared::test::TestSetup;

use crate::test::publish_tarball;

struct CountingAlloc;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(size: usize) {
  let now = CURRENT.fetch_add(size, Ordering::Relaxed) + size;
  PEAK.fetch_max(now, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAlloc {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    let ptr = unsafe { System.alloc(layout) };
    if !ptr.is_null() {
      grow(layout.size());
    }
    ptr
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    let ptr = unsafe { System.alloc_zeroed(layout) };
    if !ptr.is_null() {
      grow(layout.size());
    }
    ptr
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    unsafe { System.dealloc(ptr, layout) };
    CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
  }

  unsafe fn realloc(
    &self,
    ptr: *mut u8,
    layout: Layout,
    new_size: usize,
  ) -> *mut u8 {
    let new = unsafe { System.realloc(ptr, layout, new_size) };
    if !new.is_null() {
      if new_size > layout.size() {
        grow(new_size - layout.size());
      } else {
        CURRENT.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
      }
    }
    new
  }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
  scope: String,
  cases: Vec<Case>,
  seeds: Vec<Seed>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
  name: String,
  package: String,
  file: String,
  config_file: String,
  input_files: usize,
  input_bytes: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Seed {
  package: String,
  file: String,
  config_file: String,
  versions: Vec<String>,
}

#[tokio::test]
#[ignore = "run through `deno task perf:native`"]
async fn perf_native() {
  let dir = PathBuf::from(
    std::env::var("JSR_PERF_CORPUS").expect("JSR_PERF_CORPUS is not set"),
  );
  let out = std::env::var("JSR_PERF_OUT").expect("JSR_PERF_OUT is not set");
  let manifest: Manifest =
    serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap())
      .unwrap();

  let t = TestSetup::new().await;
  let scope = ScopeName::try_from(manifest.scope.as_str()).unwrap();
  if scope != t.scope.scope {
    t.db()
      .create_scope(
        &t.user1.user.id,
        false,
        &scope,
        t.user1.user.id,
        &ScopeDescription::default(),
      )
      .await
      .unwrap();
  }
  t.db()
    .update_scope_limits(
      &t.staff_user.user.id,
      &scope,
      Some(10_000),
      Some(10_000),
      Some(100_000),
    )
    .await
    .unwrap();

  for seed in &manifest.seeds {
    let data = Bytes::from(std::fs::read(dir.join(&seed.file)).unwrap());
    let package = PackageName::try_from(seed.package.as_str()).unwrap();
    let config_file = PackagePath::try_from(seed.config_file.as_str()).unwrap();
    for version in &seed.versions {
      let version = Version::try_from(version.as_str()).unwrap();
      let task = publish_tarball(
        &t,
        data.clone(),
        &scope,
        &package,
        &version,
        &config_file,
      )
      .await
      .unwrap();
      assert_eq!(task.status, PublishingTaskStatus::Success, "{task:?}");
    }
  }

  let version = Version::try_from("1.0.0").unwrap();
  let mut cases = serde_json::Map::new();
  for case in &manifest.cases {
    let data = Bytes::from(std::fs::read(dir.join(&case.file)).unwrap());
    let package = PackageName::try_from(case.package.as_str()).unwrap();
    let config_file = PackagePath::try_from(case.config_file.as_str()).unwrap();

    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let start = Instant::now();
    let res =
      publish_tarball(&t, data, &scope, &package, &version, &config_file).await;
    let duration_ms = start.elapsed().as_millis() as u64;
    let peak_bytes = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);

    let mut result = json!({
      "inputFiles": case.input_files,
      "inputBytes": case.input_bytes,
      "peakBytes": peak_bytes,
      "durationMs": duration_ms,
    });
    match res {
      Ok(task) => {
        let success = task.status == PublishingTaskStatus::Success;
        result["status"] = json!(if success { "success" } else { "failure" });
        if let Some(error) = task.error {
          result["errorCode"] = json!(error.code);
          result["errorMessage"] = json!(error.message);
        }
        if success {
          let tarballs = t
            .db()
            .list_npm_tarballs_for_version(&scope, &package, &version)
            .await
            .unwrap();
          if let Some(tarball) = tarballs.iter().max_by_key(|t| t.revision) {
            result["npmSize"] = json!(tarball.size);
            result["npmHash"] = json!(&tarball.sha1[..16]);
          }
          let meta = t
            .buckets
            .modules_bucket
            .download(
              shared::s3_paths::version_metadata(&scope, &package, &version)
                .into(),
            )
            .await
            .unwrap();
          if let Some(meta) = meta {
            let meta: serde_json::Value =
              serde_json::from_slice(&meta).unwrap();
            if let Some(manifest) = meta["manifest"].as_object() {
              result["outputFiles"] = json!(manifest.len());
            }
          }
        }
      }
      Err(err) => {
        result["status"] = json!("error");
        result["errorMessage"] = json!(err.to_string());
      }
    }
    eprintln!(
      "{}: {} peak {} bytes in {} ms",
      case.name, result["status"], peak_bytes, duration_ms
    );
    cases.insert(case.name.clone(), result);
  }

  std::fs::write(out, serde_json::to_vec_pretty(&cases).unwrap()).unwrap();
}
