// Copyright 2024 the JSR authors. All rights reserved. MIT license.

use std::env;
use std::fs;
use std::path::Path;

fn main() {
  let license_data_path =
    Path::new(env!("CARGO_MANIFEST_DIR")).join("license-list-data");
  let details_path = license_data_path.join("json/details");

  println!("cargo::rerun-if-changed={}", details_path.display());

  let mut store = askalono::Store::new();
  store.load_spdx(&details_path, false).unwrap();

  let out_dir = env::var("OUT_DIR").unwrap();
  write_license_tables(&store, Path::new(&out_dir));

  let mut license_ids = std::collections::BTreeSet::new();
  for key in store.licenses() {
    license_ids.insert(key.clone());
    if let Ok(aliases) = store.aliases(key) {
      license_ids.extend(aliases.iter().cloned());
    }
  }
  let mut out = String::from("&[\n");
  for id in license_ids {
    out.push_str(&format!("  {id:?},\n"));
  }
  out.push_str("]\n");
  fs::write(Path::new(&out_dir).join("license_ids.rs"), out).unwrap();

  embed_migrations(Path::new(&out_dir));
}

fn write_license_tables(store: &askalono::Store, out_dir: &Path) {
  let store = serde_json::to_value(store).unwrap();
  let mut licenses = store["licenses"]
    .as_object()
    .unwrap()
    .iter()
    .collect::<Vec<_>>();
  licenses.sort_by_key(|(name, _)| name.as_str());

  let mut entries = Vec::new();
  for (index, (_, license)) in licenses.iter().enumerate() {
    let mut texts = vec![&license["original"]];
    texts.extend(license["headers"].as_array().unwrap());
    texts.extend(license["alternates"].as_array().unwrap());
    for text in texts {
      let match_data = &text["match_data"];
      assert_eq!(match_data["n"], 2);
      let grams = match_data["map"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(gram, count)| (gram.as_str(), count.as_u64().unwrap() as u32))
        .collect::<Vec<_>>();
      let size = match_data["size"].as_u64().unwrap() as u32;
      entries.push((index as u32, size, grams));
    }
  }

  let grams = entries
    .iter()
    .flat_map(|(_, _, grams)| grams.iter().map(|(gram, _)| *gram))
    .collect::<std::collections::BTreeSet<_>>()
    .into_iter()
    .collect::<Vec<_>>();
  assert!(grams.len() < 1 << 25);

  let mut gram_text = String::new();
  let mut gram_ends = Vec::new();
  for gram in &grams {
    gram_text.push_str(gram);
    gram_ends.extend((gram_text.len() as u32).to_le_bytes());
  }

  let mut entry_table = Vec::new();
  let mut pairs = Vec::new();
  for (license, size, entry_grams) in &entries {
    let mut ids = entry_grams
      .iter()
      .map(|(gram, count)| {
        assert!(*count < 128);
        let id = grams.binary_search(gram).unwrap() as u32;
        (id << 7) | count
      })
      .collect::<Vec<_>>();
    ids.sort_unstable();
    for id in ids {
      pairs.extend(id.to_le_bytes());
    }
    entry_table.extend(((pairs.len() / 4) as u32).to_le_bytes());
    entry_table.extend(size.to_le_bytes());
    entry_table.extend(license.to_le_bytes());
  }

  let names = licenses
    .iter()
    .map(|(name, _)| name.as_str())
    .collect::<Vec<_>>();
  fs::write(out_dir.join("license_names.txt"), names.join("\n")).unwrap();
  fs::write(out_dir.join("license_grams.txt"), gram_text).unwrap();
  fs::write(out_dir.join("license_gram_ends.bin"), gram_ends).unwrap();
  fs::write(out_dir.join("license_entries.bin"), entry_table).unwrap();
  fs::write(out_dir.join("license_pairs.bin"), pairs).unwrap();
}

/// Writes `migrations.rs`, the list of migrations `db::migrate` applies. A
/// migration is a `{version}_{description}.sql` file in `migrations/`.
fn embed_migrations(out_dir: &Path) {
  let migrations_path =
    Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
  println!("cargo::rerun-if-changed={}", migrations_path.display());

  let mut migrations = fs::read_dir(&migrations_path)
    .unwrap()
    .map(|entry| entry.unwrap().path())
    .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
    .map(|path| {
      let stem = path.file_stem().unwrap().to_str().unwrap();
      let (version, description) = stem
        .split_once('_')
        .unwrap_or_else(|| panic!("invalid migration name: {stem}"));
      let version: i64 = version
        .parse()
        .unwrap_or_else(|_| panic!("invalid migration version: {stem}"));
      // Same description as sqlx's migrator recorded.
      (version, description.replace('_', " "), path)
    })
    .collect::<Vec<_>>();
  migrations.sort_by_key(|(version, ..)| *version);

  let mut out = String::from("pub static MIGRATIONS: &[Migration] = &[\n");
  for (version, description, path) in migrations {
    out.push_str(&format!(
      "  Migration {{ version: {version}, description: {description:?}, sql: include_str!({:?}) }},\n",
      path.display().to_string()
    ));
  }
  out.push_str("];\n");
  fs::write(out_dir.join("migrations.rs"), out).unwrap();
}
