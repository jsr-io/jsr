// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

use bytes::Bytes;
use deno_ast::LineAndColumnDisplay;
use deno_ast::MediaType;
use deno_ast::ModuleSpecifier;
use deno_ast::ParsedSource;
use deno_ast::SourceRange;
use deno_ast::SourceRangedForSpanned;
use deno_ast::swc::common::Span;
use deno_ast::swc::common::comments::CommentKind;
use deno_doc::ParseOutput;
use deno_error::JsErrorBox;
use deno_graph::BuildFastCheckTypeGraphOptions;
use deno_graph::BuildOptions;
use deno_graph::GraphKind;
use deno_graph::ModuleGraph;
use deno_graph::WorkspaceFastCheckOption;
use deno_graph::WorkspaceMember;
use deno_graph::analysis::ModuleInfo;
use deno_graph::ast::CapturingModuleAnalyzer;
use deno_graph::ast::ParsedSourceStore;
use deno_graph::source::LoadError;
use deno_graph::source::LoadOptions;
use deno_graph::source::NullFileSystem;
use deno_graph::source::load_data_url;
use deno_semver::StackString;
use deno_semver::jsr::JsrPackageReqReference;
use deno_semver::npm::NpmPackageReqReference;
use deno_semver::package::PackageReqReference;
use futures::FutureExt;
use once_cell::sync::Lazy;
use regex::Regex;
use regex::bytes::Regex as BytesRegex;
use tracing::Instrument;
use tracing::instrument;
use url::Url;

use crate::npm::NpmTarball;
use crate::npm::NpmTarballFiles;
use crate::npm::NpmTarballOptions;
use crate::npm::create_npm_tarball;
use crate::tarball::PublishError;

use shared::graph::JsrResolver;
use shared::graph::ModuleParser;
use shared::graph::PassthroughJsrUrlProvider;
use shared::ids::PackageName;
use shared::ids::PackagePath;
use shared::ids::ScopeName;
use shared::ids::Version;
use shared::models::DependencyKind;
use shared::models::ExportsMap;
use shared::models::PackageVersionMeta;
use shared::s3::BucketWithQueue;
use shared::s3_paths;

pub struct PackageAnalysisData {
  pub exports: ExportsMap,
  pub files: HashMap<PackagePath, Arc<[u8]>>,
}

pub struct PackageAnalysisOutput {
  pub data: PackageAnalysisData,
  pub module_graph_2: HashMap<String, ModuleInfo>,
  pub doc_nodes_bytes: Bytes,
  pub dependencies: HashSet<(DependencyKind, PackageReqReference)>,
  pub npm_tarball: NpmTarball,
  pub readme_path: Option<PackagePath>,
  pub meta: PackageVersionMeta,
}

// We have to spawn another tokio runtime, because
// `deno_graph::ModuleGraph::build` is not thread-safe.
#[cfg_attr(not(target_arch = "wasm32"), tokio::main(flavor = "current_thread"))]
pub async fn analyze_package(
  span: tracing::Span,
  registry_url: Url,
  scope: ScopeName,
  name: PackageName,
  version: Version,
  config_file: PackagePath,
  data: PackageAnalysisData,
) -> Result<PackageAnalysisOutput, PublishError> {
  analyze_package_inner(registry_url, scope, name, version, config_file, data)
    .instrument(span)
    .await
}

#[instrument(name = "analyze_package", skip(registry_url, data), err)]
async fn analyze_package_inner(
  registry_url: Url,
  scope: ScopeName,
  name: PackageName,
  version: Version,
  config_file: PackagePath,
  data: PackageAnalysisData,
) -> Result<PackageAnalysisOutput, PublishError> {
  let PackageAnalysisData { exports, files } = data;
  let mut roots = vec![];
  let mut main_entrypoint = None;

  for (key, path) in exports.iter() {
    // Path is a relative path (./foo) to the config file.
    // This is always at the root, so it's also relative to the root of the tarball.
    let path = path.strip_prefix('.').unwrap();
    let path = PackagePath::new(path.to_string()).map_err(|error| {
      PublishError::InvalidPath {
        path: path.to_string(),
        error,
      }
    })?;
    if !files.contains_key(&path) {
      return Err(PublishError::ConfigFileExportsInvalid {
        path: Box::new(config_file.clone()),
        invalid_exports: format!(
          "export '{key}' references entrypoint '{path}' which does not exist",
        ),
      });
    }
    let url = Url::parse(&format!("file://{}", path)).unwrap();

    if key == "." {
      main_entrypoint = Some(url.clone());
    }

    roots.push(url);
  }

  let module_analyzer = ModuleAnalyzer::default();

  let workspace_member = WorkspaceMember {
    base: Url::parse("file:///").unwrap(),
    name: StackString::from_string(format!("@{}/{}", scope, name)),
    version: Some(version.0.clone()),
    exports: exports.clone().into_inner(),
  };
  let workspace_members = vec![workspace_member.clone()];
  let mut graph = ModuleGraph::new(GraphKind::All);
  graph
    .build(
      roots.clone(),
      vec![],
      &SyncLoader { files: &files },
      BuildOptions {
        is_dynamic: false,
        module_analyzer: &module_analyzer,
        // todo: use the data in the package for the file system
        file_system: &NullFileSystem,
        jsr_url_provider: &PassthroughJsrUrlProvider,
        jsr_version_resolver: Default::default(),
        passthrough_jsr_specifiers: true,
        resolver: Some(&JsrResolver {
          member: workspace_member,
        }),
        npm_resolver: None,
        reporter: None,
        executor: Default::default(),
        locker: None,
        skip_dynamic_deps: false,
        module_info_cacher: Default::default(),
        unstable_bytes_imports: false,
        jsr_metadata_store: None,
        unstable_css_imports: false,
        unstable_config_imports: false,
        prefer_cached_jsr_versions: false,
      },
    )
    .instrument(tracing::info_span!("build_graph"))
    .await;
  graph
    .valid()
    .map_err(|e| PublishError::GraphError(Box::new(e)))?;
  let dependencies = collect_dependencies(&graph)?;

  for module in graph.modules() {
    // Check for global type augementation.
    // TODO(ry): this function should iterate through and returned back a
    // collection of errors instead of just the first one. That way we can say
    // everything wrong in one shot instead of the user fixing one error at a
    // time with each publish.
    let evicted = module_analyzer
      .evicted_checks
      .borrow_mut()
      .remove(module.specifier());
    if let Some(res) = evicted {
      res?;
    } else if let Some(parsed_source) = module_analyzer
      .analyzer
      .get_parsed_source(module.specifier())
    {
      check_parsed_source(&parsed_source)?;
    }
  }

  let doc_nodes = shared::docs::generate_docs(
    roots.clone(),
    &graph,
    &module_analyzer.analyzer,
  )
  .map_err(PublishError::DocError)?;

  let (mut meta, readme_path) = {
    let readme = files
      .iter()
      .find(|file| file.0.case_insensitive().is_readme());

    (
      tracing::info_span!("generate_score").in_scope(|| {
        generate_score(
          main_entrypoint.clone(),
          &doc_nodes,
          &readme,
          false,
          &exports,
        )
      }),
      readme.map(|readme| readme.0.clone()),
    )
  };

  let doc_nodes_bytes = tracing::info_span!("serialize_doc_nodes")
    .in_scope(|| shared::docs::serialize_doc_nodes(&doc_nodes));

  drop(doc_nodes);

  tracing::info_span!("build_fast_check_type_graph").in_scope(|| {
    graph.build_fast_check_type_graph(BuildFastCheckTypeGraphOptions {
      fast_check_cache: None,
      fast_check_dts: true,
      jsr_url_provider: &PassthroughJsrUrlProvider,
      es_parser: Some(&module_analyzer.analyzer),
      resolver: Default::default(),
      workspace_fast_check: WorkspaceFastCheckOption::Enabled(
        &workspace_members,
      ),
    })
  });

  meta.all_fast_check = graph
    .modules()
    .filter_map(|module| {
      if roots.contains(module.specifier()) {
        module.js()
      } else {
        None
      }
    })
    .all(|js| {
      js.maybe_types_dependency.is_some() || js.fast_check_module().is_some()
    });

  let module_graph_2 = module_analyzer.take_module_graph_2();
  drop(module_analyzer);
  let npm_tarball = create_npm_tarball(NpmTarballOptions {
    graph: &graph,
    parser: &ModuleParser,
    registry_url: &registry_url,
    scope: &scope,
    package: &name,
    version: &version,
    exports: &exports,
    files: NpmTarballFiles::WithBytes(&files),
    dependencies: dependencies.iter(),
  })
  .instrument(tracing::info_span!("create_npm_tarball"))
  .await
  .map_err(PublishError::NpmTarballError)?;
  drop(graph);

  let info = shared::docs::get_docs_info(&exports, None);

  let doc_nodes = shared::docs::deserialize_doc_nodes_v2(&doc_nodes_bytes)
    .map_err(|e| PublishError::DocError(e.into()))?;
  let ctx = shared::docs::get_generate_ctx(
    "/doc".to_string(),
    doc_nodes,
    main_entrypoint,
    info.rewrite_map,
    scope,
    name,
    version,
    true,
    shared::models::RuntimeCompat {
      browser: None,
      deno: None,
      node: None,
      workerd: None,
      bun: None,
    },
    false,
    registry_url.to_string(),
    None,
    Default::default(),
    Default::default(),
    // only symbols are counted from this ctx, so a plain markdown
    // renderer without highlighting or sanitizing is enough
    deno_doc::html::comrak::create_renderer(None, None, None),
  );
  meta.symbol_count =
    Some(tracing::info_span!("count_symbols").in_scope(|| count_symbols(&ctx)));

  Ok(PackageAnalysisOutput {
    data: PackageAnalysisData { exports, files },
    module_graph_2,
    doc_nodes_bytes,
    dependencies,
    npm_tarball,
    readme_path,
    meta,
  })
}

static INDENTED_CODE_BLOCK_RE: Lazy<BytesRegex> =
  Lazy::new(|| BytesRegex::new(r#"\n\s*?\n( {4}|\t)[^\S\n]*\S"#).unwrap());

fn generate_score(
  main_entrypoint: Option<ModuleSpecifier>,
  documents_by_url: &ParseOutput,
  readme: &Option<(&PackagePath, &Arc<[u8]>)>,
  all_fast_check: bool,
  exports: &ExportsMap,
) -> PackageVersionMeta {
  let main_entrypoint_doc = main_entrypoint.as_ref().map(|main_entrypoint| {
    &documents_by_url.get(main_entrypoint).unwrap().module_doc
  });

  let has_readme_examples = readme.is_some_and(|(_, readme)| {
    readme
      .windows(3)
      .any(|chars| chars == b"```" || chars == b"~~~")
      || INDENTED_CODE_BLOCK_RE.is_match(readme)
  }) || main_entrypoint_doc.is_some_and(|js_doc| {
    js_doc
      .doc
      .as_ref()
      .is_some_and(|doc| doc.contains("```") || doc.contains("~~~"))
      || js_doc
        .tags
        .iter()
        .any(|tag| matches!(tag, deno_doc::js_doc::JsDocTag::Example { .. }))
  });

  let entrypoints_without_docs = entrypoints_missing_module_doc(
    documents_by_url,
    main_entrypoint,
    readme.is_some(),
    exports,
  );

  PackageVersionMeta {
    has_readme: readme.is_some()
      || main_entrypoint_doc
        .is_some_and(|doc| doc.doc.as_ref().is_some_and(|doc| !doc.is_empty())),
    has_readme_examples,
    all_entrypoints_docs: entrypoints_without_docs.is_empty(),
    entrypoints_without_docs,
    percentage_documented_symbols: percentage_of_symbols_with_docs(
      documents_by_url,
    ),
    all_fast_check,
    has_provenance: false, // Provenance score is updated after version publish
    // filled in once the render context exists, see `count_symbols`
    symbol_count: None,
  }
}

/// Counts the symbols the generated docs actually list for a package: every
/// exported symbol of every entrypoint, plus namespace members, minus the ones
/// hidden from the listings (`@internal` and non-exported types).
///
/// Deduplicated per `(file, qualified name)` the same way the search index is,
/// so a symbol re-exported from several entrypoints counts once per entrypoint
/// it is documented under, and never twice within one. Class/interface members
/// are not counted: they are part of their parent symbol, not separate entries
/// in the listings.
fn count_symbols(ctx: &deno_doc::html::GenerateCtx) -> u32 {
  use deno_doc::html::DocNodeWithContext;
  use std::borrow::Cow;

  fn visit<'a>(
    ctx: &'a deno_doc::html::GenerateCtx,
    path: &str,
    seen: &mut HashSet<u64>,
    parent_node: Option<&'a DocNodeWithContext>,
    nodes: Box<dyn Iterator<Item = Cow<'a, DocNodeWithContext>> + 'a>,
    visited_refs: &mut HashSet<deno_doc::Location>,
  ) {
    for node in nodes {
      let mut has_reference = false;

      for decl in &node.declarations {
        if matches!(decl.def, deno_doc::node::DeclarationDef::Namespace(..)) {
          let children = node.namespace_children.clone().unwrap();
          let node = Arc::new(node.clone().into_owned());
          visit_owned(ctx, path, seen, &node, &children, visited_refs);
        }

        if let Some(reference) = decl.reference_def() {
          has_reference = true;
          if visited_refs.insert(reference.target.clone()) {
            visit(
              ctx,
              path,
              seen,
              parent_node,
              Box::new(ctx.resolve_reference(parent_node, &reference.target)),
              visited_refs,
            );
            visited_refs.remove(&reference.target);
          }
        }
      }

      if has_reference {
        let non_ref_decls: Vec<_> = node
          .declarations
          .iter()
          .filter(|d| d.reference_def().is_none())
          .cloned()
          .collect();
        if !non_ref_decls.is_empty() {
          let mut stripped = (*node).clone();
          Arc::make_mut(&mut stripped.inner).declarations = non_ref_decls;
          record(ctx, path, seen, &stripped);
        }
      } else {
        record(ctx, path, seen, &node);
      }
    }
  }

  fn visit_owned(
    ctx: &deno_doc::html::GenerateCtx,
    path: &str,
    seen: &mut HashSet<u64>,
    parent_node: &Arc<DocNodeWithContext>,
    children: &Arc<Vec<DocNodeWithContext>>,
    visited_refs: &mut HashSet<deno_doc::Location>,
  ) {
    visit(
      ctx,
      path,
      seen,
      Some(parent_node),
      Box::new(children.iter().map(Cow::Borrowed)),
      visited_refs,
    );
  }

  fn record(
    ctx: &deno_doc::html::GenerateCtx,
    path: &str,
    seen: &mut HashSet<u64>,
    node: &DocNodeWithContext,
  ) {
    use std::hash::Hash;
    use std::hash::Hasher;
    if node.is_internal(ctx) {
      return;
    }
    let mut hasher = std::hash::DefaultHasher::new();
    path.hash(&mut hasher);
    for qualifier in node.ns_qualifiers.iter() {
      hasher.write(qualifier.as_bytes());
      hasher.write_u8(b'.');
    }
    hasher.write(node.get_name().as_bytes());
    hasher.write_u8(0xff);
    seen.insert(hasher.finish());
  }

  let mut seen = HashSet::new();
  for (short_path, nodes) in &ctx.doc_nodes {
    visit(
      ctx,
      &short_path.path,
      &mut seen,
      None,
      Box::new(nodes.iter().map(Cow::Borrowed)),
      &mut HashSet::new(),
    );
  }

  seen.len() as u32
}

/// Cap on how many undocumented entrypoints are recorded in
/// `PackageVersionMeta`. The full list is unbounded (one entry per export) and
/// `meta` is stored in the database and returned in API responses, so a
/// package with tens of thousands of undocumented entrypoints would bloat
/// both (jsr-io/jsr#1505). `all_entrypoints_docs` stays accurate: a capped
/// list is non-empty iff the uncapped list was.
pub(crate) const MAX_ENTRYPOINTS_WITHOUT_DOCS: usize = 100;

fn entrypoints_missing_module_doc(
  documents_by_url: &ParseOutput,
  main_entrypoint: Option<ModuleSpecifier>,
  has_readme: bool,
  exports: &ExportsMap,
) -> Vec<String> {
  // Build a reverse map from file URL to export key. Keys must go through
  // Url::parse so they match the percent-encoded specifiers in documents_by_url
  // (see analyze_package_inner above).
  let url_to_export: HashMap<String, String> = exports
    .iter()
    .map(|(key, path)| {
      let path = path.strip_prefix('.').unwrap_or(path.as_str());
      let url = Url::parse(&format!("file://{}", path)).unwrap();
      (url.to_string(), key.clone())
    })
    .collect();

  let mut missing = Vec::new();

  for (specifier, document) in documents_by_url {
    // Skip WASM and JSON modules as their docs are auto-generated or can't have docs
    if specifier.path().ends_with(".wasm")
      || specifier.path().ends_with(".json")
    {
      continue;
    }
    if !document.module_doc.is_empty() {
      continue;
    }

    if main_entrypoint
      .as_ref()
      .is_some_and(|main_entrypoint| main_entrypoint == specifier)
      && has_readme
    {
      continue;
    }

    // Modules that export a single documented symbol count as having module-level
    // docs (jsr-io/jsr#183).
    let mut exported_symbols = document.symbols.iter().filter(|symbol| {
      symbol.declarations.iter().any(|decl| {
        decl.declaration_kind != deno_doc::node::DeclarationKind::Private
      })
    });
    if let (Some(symbol), None) =
      (exported_symbols.next(), exported_symbols.next())
      && symbol_has_doc(symbol, documents_by_url)
    {
      continue;
    }

    let name = url_to_export
      .get(specifier.as_str())
      .cloned()
      .unwrap_or_else(|| specifier.path().to_string());
    missing.push(name);
  }

  missing.truncate(MAX_ENTRYPOINTS_WITHOUT_DOCS);
  missing
}

fn symbol_has_doc(
  symbol: &deno_doc::node::Symbol,
  documents_by_url: &ParseOutput,
) -> bool {
  symbol.declarations.iter().any(|decl| {
    if decl.declaration_kind == deno_doc::node::DeclarationKind::Private {
      return false;
    }
    if !decl.js_doc.is_empty() {
      return true;
    }
    if let deno_doc::node::DeclarationDef::Reference(ref_def) = &decl.def
      && let Ok(target_url) = ModuleSpecifier::parse(&ref_def.target.filename)
      && let Some(target_doc) = documents_by_url.get(&target_url)
    {
      return target_doc.symbols.iter().any(|target_sym| {
        target_sym.declarations.iter().any(|target_decl| {
          target_decl.location == ref_def.target
            && target_decl.declaration_kind
              != deno_doc::node::DeclarationKind::Private
            && !target_decl.js_doc.is_empty()
        })
      });
    }
    false
  })
}

fn percentage_of_symbols_with_docs(documents_by_url: &ParseOutput) -> f32 {
  let mut total_symbols = 0;
  let mut documented_symbols = 0;

  for (specifier, document) in documents_by_url {
    // Skip WASM modules as their docs are auto-generated from binary
    if specifier.path().ends_with(".wasm") {
      continue;
    }

    // Skip JSON modules as they can't have JSDoc documentation
    if specifier.path().ends_with(".json") {
      continue;
    }

    for symbol in &document.symbols {
      let non_private_decls: Vec<_> = symbol
        .declarations
        .iter()
        .filter(|decl| {
          decl.declaration_kind != deno_doc::node::DeclarationKind::Private
            // Skip re-export references: their docs live at the target
            // declaration, which is counted where it is defined. Counting the
            // (always doc-less) reference too would double-count every
            // re-exported symbol as undocumented (jsr-io/jsr#988).
            && !matches!(
              &decl.def,
              deno_doc::node::DeclarationDef::Reference(_)
            )
        })
        .collect();

      // For function overloads, skip the implementation signature (has_body: true)
      // as it is not user-facing and its docs don't appear in generated documentation.
      // We require *all* non-private decls to be Function variants so that
      // declaration-merging cases (e.g. `function foo() {}` + `namespace foo {}`)
      // are not treated as overloads.
      let has_overloads = non_private_decls.len() > 1
        && non_private_decls.iter().all(|decl| {
          matches!(&decl.def, deno_doc::node::DeclarationDef::Function(_))
        });

      for decl in &non_private_decls {
        if has_overloads
          && let deno_doc::node::DeclarationDef::Function(fn_def) = &decl.def
          && fn_def.has_body
        {
          continue;
        }

        total_symbols += 1;

        if !decl.js_doc.is_empty() {
          documented_symbols += 1;
        }
      }
    }
  }

  if total_symbols == 0 {
    return 1.0;
  }

  (documented_symbols as f32) / (total_symbols as f32)
}

struct SyncLoader<'a> {
  files: &'a HashMap<PackagePath, Arc<[u8]>>,
}

impl SyncLoader<'_> {
  fn load_sync(
    &self,
    specifier: &ModuleSpecifier,
  ) -> deno_graph::source::LoadResult {
    match specifier.scheme() {
      "file" => {
        let Ok(path) = PackagePath::new(specifier.path().to_string()) else {
          return Ok(None);
        };
        let Some(bytes) = self.files.get(&path).cloned() else {
          return Ok(None);
        };
        Ok(Some(deno_graph::source::LoadResponse::Module {
          content: bytes,
          mtime: None,
          specifier: specifier.clone(),
          maybe_headers: None,
        }))
      }
      "http" | "https" | "node" | "npm" | "jsr" | "bun" | "virtual"
      | "cloudflare" => Ok(Some(deno_graph::source::LoadResponse::External {
        specifier: specifier.clone(),
      })),
      "data" => load_data_url(specifier)
        .map_err(|e| LoadError::Other(Arc::new(JsErrorBox::from_err(e)))),
      _ => Ok(None),
    }
  }
}

impl deno_graph::source::Loader for SyncLoader<'_> {
  fn load(
    &self,
    specifier: &ModuleSpecifier,
    _options: LoadOptions,
  ) -> deno_graph::source::LoadFuture {
    let result = self.load_sync(specifier);
    async move { result }.boxed()
  }
}

pub struct RebuildNpmTarballData {
  pub scope: ScopeName,
  pub name: PackageName,
  pub version: Version,
  pub exports: ExportsMap,
  pub files: HashSet<PackagePath>,
  pub dependencies: Vec<(DependencyKind, PackageReqReference)>,
}

// We have to spawn another tokio runtime, because
// `deno_graph::ModuleGraph::build` is not thread-safe.
#[cfg_attr(not(target_arch = "wasm32"), tokio::main(flavor = "current_thread"))]
pub async fn rebuild_npm_tarball(
  span: tracing::Span,
  registry_url: Url,
  modules_bucket: BucketWithQueue,
  data: RebuildNpmTarballData,
) -> Result<NpmTarball, anyhow::Error> {
  rebuild_npm_tarball_inner(registry_url, modules_bucket, data)
    .instrument(span)
    .await
}

#[instrument(
  name = "rebuild_npm_tarball",
  skip(registry_url, modules_bucket, data)
)]
async fn rebuild_npm_tarball_inner(
  registry_url: Url,
  modules_bucket: BucketWithQueue,
  data: RebuildNpmTarballData,
) -> Result<NpmTarball, anyhow::Error> {
  let RebuildNpmTarballData {
    scope,
    name,
    version,
    exports,
    files,
    dependencies,
  } = data;

  let mut roots = vec![];
  for (_, path) in exports.iter() {
    // Path is a relative path (./foo) to config file. This is always at the root,
    // so it's also relative to the root of the tarball.
    let path = path.strip_prefix('.').unwrap();
    let path = PackagePath::new(path.to_string()).map_err(|error| {
      PublishError::InvalidPath {
        path: path.to_string(),
        error,
      }
    })?;
    let url = Url::parse(&format!("file://{}", path)).unwrap();
    roots.push(url);
  }

  let module_analyzer = ModuleAnalyzer::default();

  let mut graph = deno_graph::ModuleGraph::new(GraphKind::All);
  let workspace_member = WorkspaceMember {
    base: Url::parse("file:///").unwrap(),
    name: StackString::from_string(format!("@{}/{}", scope, name)),
    version: Some(version.0.clone()),
    exports: exports.clone().into_inner(),
  };
  let workspace_members = vec![workspace_member.clone()];
  graph
    .build(
      roots.clone(),
      vec![],
      &S3Loader {
        files: &files,
        bucket: &modules_bucket,
        scope: &scope,
        name: &name,
        version: &version,
      },
      BuildOptions {
        is_dynamic: false,
        module_analyzer: &module_analyzer,
        // todo: use the data in the package for the file system
        file_system: &NullFileSystem,
        jsr_url_provider: &PassthroughJsrUrlProvider,
        jsr_version_resolver: Default::default(),
        passthrough_jsr_specifiers: true,
        resolver: Some(&JsrResolver {
          member: workspace_member,
        }),
        npm_resolver: Default::default(),
        reporter: Default::default(),
        executor: Default::default(),
        locker: None,
        skip_dynamic_deps: false,
        module_info_cacher: Default::default(),
        unstable_bytes_imports: false,
        jsr_metadata_store: None,
        unstable_css_imports: false,
        unstable_config_imports: false,
        prefer_cached_jsr_versions: false,
      },
    )
    .await;
  graph.valid()?;
  graph.build_fast_check_type_graph(BuildFastCheckTypeGraphOptions {
    fast_check_cache: Default::default(),
    fast_check_dts: true,
    jsr_url_provider: &PassthroughJsrUrlProvider,
    es_parser: Some(&module_analyzer.analyzer),
    resolver: None,
    workspace_fast_check: WorkspaceFastCheckOption::Enabled(&workspace_members),
  });
  drop(module_analyzer);

  let npm_tarball = create_npm_tarball(NpmTarballOptions {
    graph: &graph,
    parser: &ModuleParser,
    registry_url: &registry_url,
    scope: &scope,
    package: &name,
    version: &version,
    exports: &exports,
    files: NpmTarballFiles::FromBucket {
      files: &files,
      modules_bucket: &modules_bucket,
    },
    dependencies: dependencies.iter(),
  })
  .await?;

  Ok(npm_tarball)
}

struct S3Loader<'a> {
  files: &'a HashSet<PackagePath>,
  bucket: &'a BucketWithQueue,
  scope: &'a ScopeName,
  name: &'a PackageName,
  version: &'a Version,
}

impl S3Loader<'_> {
  fn load_inner(
    &self,
    specifier: &ModuleSpecifier,
  ) -> deno_graph::source::LoadFuture {
    let specifier = specifier.clone();
    match specifier.scheme() {
      "file" => {
        let Ok(path) = PackagePath::new(specifier.path().to_string()) else {
          return async move { Ok(None) }.boxed();
        };
        if !self.files.contains(&path) {
          return async move { Ok(None) }.boxed();
        };
        let s3_path =
          s3_paths::file_path(self.scope, self.name, self.version, &path);
        let bucket = self.bucket.clone();
        async move {
          let Some(bytes) = bucket
            .download(s3_path.into())
            .await
            .map_err(|e| LoadError::Other(Arc::new(JsErrorBox::from_err(e))))?
          else {
            return Ok(None);
          };
          Ok(Some(deno_graph::source::LoadResponse::Module {
            content: bytes.to_vec().into(),
            mtime: None,
            specifier,
            maybe_headers: None,
          }))
        }
        .boxed()
      }
      "http" | "https" | "node" | "npm" | "jsr" | "bun" | "virtual"
      | "cloudflare" => async move {
        Ok(Some(deno_graph::source::LoadResponse::External {
          specifier,
        }))
      }
      .boxed(),
      "data" => async move {
        load_data_url(&specifier)
          .map_err(|e| LoadError::Other(Arc::new(JsErrorBox::from_err(e))))
      }
      .boxed(),
      _ => async move { Ok(None) }.boxed(),
    }
  }
}

impl deno_graph::source::Loader for S3Loader<'_> {
  fn load(
    &self,
    specifier: &ModuleSpecifier,
    _options: LoadOptions,
  ) -> deno_graph::source::LoadFuture {
    self.load_inner(specifier)
  }
}

pub struct ModuleAnalyzer {
  pub analyzer: CapturingModuleAnalyzer,
  pub module_info: RefCell<HashMap<Url, ModuleInfo>>,
  evicted_checks: RefCell<HashMap<Url, Result<(), PublishError>>>,
}

impl Default for ModuleAnalyzer {
  fn default() -> Self {
    Self {
      analyzer: CapturingModuleAnalyzer::new(
        Some(Box::new(ModuleParser)),
        None,
      ),
      module_info: Default::default(),
      evicted_checks: Default::default(),
    }
  }
}

impl ModuleAnalyzer {
  fn take_module_graph_2(&self) -> HashMap<String, ModuleInfo> {
    std::mem::take(&mut *self.module_info.borrow_mut())
      .into_iter()
      .filter_map(|(url, info)| {
        if url.scheme() == "file" {
          let path = url.path();
          Some((path.to_string(), info))
        } else {
          None
        }
      })
      .collect()
  }
}

#[async_trait::async_trait(?Send)]
impl deno_graph::analysis::ModuleAnalyzer for ModuleAnalyzer {
  async fn analyze(
    &self,
    specifier: &ModuleSpecifier,
    source: Arc<str>,
    media_type: MediaType,
  ) -> Result<ModuleInfo, JsErrorBox> {
    let module_info =
      self.analyzer.analyze(specifier, source, media_type).await?;
    if matches!(
      media_type,
      MediaType::JavaScript | MediaType::Mjs | MediaType::Jsx
    ) && module_info.self_types_specifier.is_some()
      && let Some(parsed_source) = self.analyzer.remove_parsed_source(specifier)
    {
      self
        .evicted_checks
        .borrow_mut()
        .insert(specifier.clone(), check_parsed_source(&parsed_source));
    }
    self
      .module_info
      .borrow_mut()
      .insert(specifier.clone(), module_info.clone());
    Ok(module_info)
  }
}

fn check_parsed_source(
  parsed_source: &ParsedSource,
) -> Result<(), PublishError> {
  check_for_banned_extensions(parsed_source)?;
  check_for_banned_syntax(parsed_source)?;
  check_for_banned_triple_slash_directives(parsed_source)
}

fn collect_dependencies(
  graph: &ModuleGraph,
) -> Result<HashSet<(DependencyKind, PackageReqReference)>, PublishError> {
  let mut dependencies = HashSet::new();

  for module in graph.modules() {
    match module.specifier().scheme() {
      "npm" => {
        let res = NpmPackageReqReference::from_str(module.specifier().as_str());
        match res {
          Ok(req) => {
            if req.req().version_req.version_text() == "*" {
              return Err(PublishError::NpmMissingConstraint(req));
            } else {
              dependencies.insert((DependencyKind::Npm, req.into_inner()));
            }
          }
          Err(err) => {
            return Err(PublishError::InvalidNpmSpecifier(err));
          }
        }
      }
      "jsr" => {
        let res = JsrPackageReqReference::from_str(module.specifier().as_str());
        match res {
          Ok(req) => {
            if req.req().version_req.version_text() == "*" {
              return Err(PublishError::JsrMissingConstraint(req));
            } else {
              dependencies.insert((DependencyKind::Jsr, req.into_inner()));
            }
          }
          Err(err) => {
            return Err(PublishError::InvalidJsrSpecifier(err));
          }
        }
      }
      "file" | "data" | "node" | "bun" | "virtual" | "cloudflare" => {}
      "http" | "https" => {
        return Err(PublishError::InvalidExternalImport {
          specifier: module.specifier().to_string(),
          info: "http(s) import".to_string(),
        });
      }
      _ => {
        return Err(PublishError::InvalidExternalImport {
          specifier: module.specifier().to_string(),
          info: "unsupported scheme".to_string(),
        });
      }
    }
  }

  Ok(dependencies)
}

fn check_for_banned_extensions(
  parsed_source: &ParsedSource,
) -> Result<(), PublishError> {
  match parsed_source.media_type() {
    deno_ast::MediaType::Cjs | deno_ast::MediaType::Cts => {
      Err(PublishError::CommonJs {
        specifier: parsed_source.specifier().to_string(),
        line: 0,
        column: 0,
      })
    }
    _ => Ok(()),
  }
}

fn check_for_banned_syntax(
  parsed_source: &ParsedSource,
) -> Result<(), PublishError> {
  use deno_ast::swc::ast;

  let line_col = |range: &SourceRange| -> (usize, usize) {
    let LineAndColumnDisplay {
      line_number,
      column_number,
    } = parsed_source
      .text_info_lazy()
      .line_and_column_display(range.start);
    (line_number, column_number)
  };

  for i in parsed_source.program_ref().body() {
    match i {
      deno_ast::ModuleItemRef::ModuleDecl(n) => match n {
        ast::ModuleDecl::TsNamespaceExport(n) => {
          let (line, column) = line_col(&n.range());
          return Err(PublishError::GlobalTypeAugmentation {
            specifier: parsed_source.specifier().to_string(),
            line,
            column,
          });
        }
        ast::ModuleDecl::TsExportAssignment(n) => {
          let (line, column) = line_col(&n.range());
          return Err(PublishError::GlobalTypeAugmentation {
            specifier: parsed_source.specifier().to_string(),
            line,
            column,
          });
        }
        ast::ModuleDecl::TsImportEquals(n) => match n.module_ref {
          ast::TsModuleRef::TsExternalModuleRef(_) => {
            let (line, column) = line_col(&n.range());
            return Err(PublishError::CommonJs {
              specifier: parsed_source.specifier().to_string(),
              line,
              column,
            });
          }
          _ => {
            continue;
          }
        },
        ast::ModuleDecl::Import(n) => {
          if let Some(with) = &n.with {
            let range = Span::new(n.src.span.hi(), with.span.lo()).range();
            let keyword = parsed_source.text_info_lazy().range_text(&range);
            if keyword.contains("assert") {
              let (line, column) = line_col(&with.span.range());
              return Err(PublishError::BannedImportAssertion {
                specifier: parsed_source.specifier().to_string(),
                line,
                column,
              });
            }
          }
        }
        ast::ModuleDecl::ExportNamed(n) => {
          if let Some(with) = &n.with {
            let src = n.src.as_ref().unwrap();
            let range = Span::new(src.span.hi(), with.span.lo()).range();
            let keyword = parsed_source.text_info_lazy().range_text(&range);
            if keyword.contains("assert") {
              let (line, column) = line_col(&with.span.range());
              return Err(PublishError::BannedImportAssertion {
                specifier: parsed_source.specifier().to_string(),
                line,
                column,
              });
            }
          }
        }
        ast::ModuleDecl::ExportAll(n) => {
          if let Some(with) = &n.with {
            let range = Span::new(n.src.span.hi(), with.span.lo()).range();
            let keyword = parsed_source.text_info_lazy().range_text(&range);
            if keyword.contains("assert") {
              let (line, column) = line_col(&with.span.range());
              return Err(PublishError::BannedImportAssertion {
                specifier: parsed_source.specifier().to_string(),
                line,
                column,
              });
            }
          }
        }
        _ => continue,
      },
      deno_ast::ModuleItemRef::Stmt(n) => match n {
        ast::Stmt::Decl(ast::Decl::TsModule(n)) => {
          if n.global {
            let (line, column) = line_col(&n.range());
            return Err(PublishError::GlobalTypeAugmentation {
              specifier: parsed_source.specifier().to_string(),
              line,
              column,
            });
          }
          match &n.id {
            ast::TsModuleName::Str(n) => {
              let (line, column) = line_col(&n.range());
              return Err(PublishError::GlobalTypeAugmentation {
                specifier: parsed_source.specifier().to_string(),
                line,
                column,
              });
            }
            _ => continue,
          }
        }
        _ => continue,
      },
    }
  }
  Ok(())
}

static TRIPLE_SLASH_RE: Lazy<Regex> = Lazy::new(|| {
  Regex::new(
    r#"^/\s+<reference\s+(no-default-lib\s*=\s*"true"|lib\s*=\s*("[^"]+"|'[^']+'))\s*/>\s*$"#,
  )
  .unwrap()
});

fn check_for_banned_triple_slash_directives(
  parsed_source: &ParsedSource,
) -> Result<(), PublishError> {
  let Some(comments) = parsed_source.get_leading_comments() else {
    return Ok(());
  };
  for comment in comments {
    if comment.kind != CommentKind::Line {
      continue;
    }
    if TRIPLE_SLASH_RE.is_match(&comment.text) {
      let lc = parsed_source
        .text_info_lazy()
        .line_and_column_display(comment.range().start);
      return Err(PublishError::BannedTripleSlashDirectives {
        specifier: parsed_source.specifier().to_string(),
        line: lc.line_number,
        column: lc.column_number,
      });
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  fn parse(source: &str) -> deno_ast::ParsedSource {
    let media_type = deno_ast::MediaType::TypeScript;
    parse_with_media_type(source, media_type)
  }

  fn parse_with_media_type(
    source: &str,
    media_type: deno_ast::MediaType,
  ) -> deno_ast::ParsedSource {
    let specifier = deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap();
    deno_ast::parse_module(deno_ast::ParseParams {
      specifier,
      text: source.into(),
      media_type,
      capture_tokens: false,
      scope_analysis: false,
      maybe_syntax: None,
    })
    .unwrap()
  }

  #[test]
  fn banned_extensions() {
    let x =
      parse_with_media_type("let x = 1;", deno_ast::MediaType::TypeScript);
    assert!(super::check_for_banned_extensions(&x).is_ok());

    let x = parse_with_media_type("let x = 1;", deno_ast::MediaType::Cjs);
    let err = super::check_for_banned_extensions(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::CommonJs { .. }),
      "{err:?}",
    );

    let x = parse_with_media_type("let x = 1;", deno_ast::MediaType::Cts);
    let err = super::check_for_banned_extensions(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::CommonJs { .. }),
      "{err:?}",
    );
  }

  #[test]
  fn banned_triple_slash_directives() {
    let x = parse("let x = 1;");
    assert!(super::check_for_banned_triple_slash_directives(&x).is_ok());

    let x = parse("/// <reference lib=\"dom\" />");
    let err = super::check_for_banned_triple_slash_directives(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedTripleSlashDirectives { .. }),
      "{err:?}",
    );

    let x = parse("/// <reference no-default-lib=\"true\" />");
    let err = super::check_for_banned_triple_slash_directives(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedTripleSlashDirectives { .. }),
      "{err:?}",
    );

    let x = parse("///   <reference   no-default-lib=\"true\"/>");
    let err = super::check_for_banned_triple_slash_directives(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedTripleSlashDirectives { .. }),
      "{err:?}",
    );

    let x = parse("///   <reference   no-default-lib = \"true\"/>");
    let err = super::check_for_banned_triple_slash_directives(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedTripleSlashDirectives { .. }),
      "{err:?}",
    );

    let x = parse("    /// <reference   lib = \"dom\"/>");
    let err = super::check_for_banned_triple_slash_directives(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedTripleSlashDirectives { .. }),
      "{err:?}",
    );

    let x = parse("   ///   <reference   lib = \'dom\'/>");
    let err = super::check_for_banned_triple_slash_directives(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedTripleSlashDirectives { .. }),
      "{err:?}",
    );

    let x = parse("   //  /   <reference   lib = \'dom\'/>");
    super::check_for_banned_triple_slash_directives(&x).unwrap();

    let x = parse("   ///   <reference   lib = \'dom\'/>  asdasd");
    super::check_for_banned_triple_slash_directives(&x).unwrap();

    let x = parse("   //some text here/   <reference   lib = \'dom\'/>");
    super::check_for_banned_triple_slash_directives(&x).unwrap();

    let x = parse("/** /   <reference   lib = \'dom\'/> */");
    super::check_for_banned_triple_slash_directives(&x).unwrap();
  }

  #[test]
  fn banned_syntax() {
    let x = parse("let x = 1;");
    assert!(super::check_for_banned_syntax(&x).is_ok());

    let x = parse("global {}");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::GlobalTypeAugmentation { .. }),
      "{err:?}",
    );

    let x = parse("let x = 1; global {}");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::GlobalTypeAugmentation { .. }),
      "{err:?}",
    );

    let x = parse("declare module foo { }");
    assert!(super::check_for_banned_syntax(&x).is_ok());

    let x = parse("declare module \"x\" { }");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::GlobalTypeAugmentation { .. }),
      "{err:?}",
    );

    let x = parse("import foo from \"foo\"");
    assert!(super::check_for_banned_syntax(&x).is_ok());

    let x = parse("export as namespace React;");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::GlobalTypeAugmentation { .. }),
      "{err:?}",
    );

    let x = parse("export = {}");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::GlobalTypeAugmentation { .. }),
      "{err:?}",
    );

    let x = parse("import express = require('foo');");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::CommonJs { .. }),
      "{err:?}",
    );

    let x = parse("import express = React.foo;");
    assert!(super::check_for_banned_syntax(&x).is_ok());

    let x = parse("import './data.json' assert { type: 'json' }");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedImportAssertion { .. }),
      "{err:?}",
    );

    let x = parse("export { a } from './data.json' assert { type: 'json' }");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedImportAssertion { .. }),
      "{err:?}",
    );

    let x = parse("export * from './data.json' assert { type: 'json' }");
    let err = super::check_for_banned_syntax(&x).unwrap_err();
    assert!(
      matches!(err, super::PublishError::BannedImportAssertion { .. }),
      "{err:?}",
    );

    let x = parse("export * from './data.json' with { type: 'json' }");
    assert!(super::check_for_banned_syntax(&x).is_ok(), "{err:?}",);
  }

  fn make_location() -> deno_doc::Location {
    deno_doc::Location {
      filename: "file:///mod.ts".into(),
      line: 0,
      col: 0,
      byte_index: 0,
    }
  }

  fn make_js_doc(doc: Option<&str>) -> deno_doc::js_doc::JsDoc {
    deno_doc::js_doc::JsDoc {
      doc: doc.map(|d| d.into()),
      tags: Box::new([]),
    }
  }

  fn make_fn_decl(has_body: bool) -> deno_doc::node::DeclarationDef {
    deno_doc::node::DeclarationDef::Function(Box::new(
      deno_doc::function::FunctionDef {
        def_name: None,
        params: vec![],
        return_type: None,
        has_body,
        is_async: false,
        is_generator: false,
        type_params: Box::new([]),
        decorators: Box::new([]),
      },
    ))
  }

  fn make_var_decl() -> deno_doc::node::DeclarationDef {
    deno_doc::node::DeclarationDef::Variable(Box::new(
      deno_doc::variable::VariableDef {
        ts_type: None,
        kind: deno_ast::swc::ast::VarDeclKind::Const,
      },
    ))
  }

  fn make_declaration(
    js_doc: deno_doc::js_doc::JsDoc,
    def: deno_doc::node::DeclarationDef,
  ) -> deno_doc::node::Declaration {
    deno_doc::node::Declaration {
      location: make_location(),
      declaration_kind: deno_doc::node::DeclarationKind::Export,
      js_doc,
      def,
    }
  }

  fn make_symbol(
    name: &str,
    declarations: Vec<deno_doc::node::Declaration>,
  ) -> std::sync::Arc<deno_doc::node::Symbol> {
    std::sync::Arc::new(deno_doc::node::Symbol {
      name: name.into(),
      is_default: false,
      declarations,
    })
  }

  fn make_document(
    module_doc: deno_doc::js_doc::JsDoc,
    symbols: Vec<std::sync::Arc<deno_doc::node::Symbol>>,
  ) -> deno_doc::node::Document {
    deno_doc::node::Document {
      module_doc,
      imports: vec![],
      symbols,
    }
  }

  #[test]
  fn percentage_docs_skips_overload_implementation() {
    // Overloaded function: two overload signatures (documented) + one implementation (undocumented)
    let symbol = make_symbol(
      "func",
      vec![
        make_declaration(
          make_js_doc(Some("String variant.")),
          make_fn_decl(false),
        ),
        make_declaration(
          make_js_doc(Some("Number variant.")),
          make_fn_decl(false),
        ),
        make_declaration(make_js_doc(None), make_fn_decl(true)),
      ],
    );
    let doc = make_document(make_js_doc(None), vec![symbol]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap(),
      doc,
    );

    // Should be 100% because the implementation is skipped
    let pct = super::percentage_of_symbols_with_docs(&output);
    assert!(
      (pct - 1.0).abs() < f32::EPSILON,
      "Expected 100% but got {:.0}%",
      pct * 100.0,
    );
  }

  #[test]
  fn percentage_docs_counts_single_function_normally() {
    // A single function (no overloads): implementation counts normally
    let symbol = make_symbol(
      "func",
      vec![make_declaration(make_js_doc(None), make_fn_decl(true))],
    );
    let doc = make_document(make_js_doc(None), vec![symbol]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap(),
      doc,
    );

    let pct = super::percentage_of_symbols_with_docs(&output);
    assert!(
      pct.abs() < f32::EPSILON,
      "Expected 0% but got {:.0}%",
      pct * 100.0,
    );
  }

  #[test]
  fn percentage_docs_skips_json_modules() {
    let symbol = make_symbol(
      "data",
      vec![make_declaration(make_js_doc(None), make_var_decl())],
    );
    let doc = make_document(make_js_doc(None), vec![symbol]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///data.json").unwrap(),
      doc,
    );

    // JSON modules are skipped entirely, so default is 1.0
    let pct = super::percentage_of_symbols_with_docs(&output);
    assert!(
      (pct - 1.0).abs() < f32::EPSILON,
      "Expected 100% but got {:.0}%",
      pct * 100.0,
    );
  }

  // Regression test for jsr-io/jsr#988: a symbol re-exported from another
  // entrypoint appears there as a doc-less `Reference` declaration; it must
  // not be counted as an undocumented symbol.
  #[test]
  fn percentage_docs_skips_reexport_references() {
    let target_location = deno_doc::Location {
      filename: "file:///util.ts".into(),
      line: 1,
      col: 0,
      byte_index: 19,
    };

    // util.ts: the actual (documented) definition.
    let util_symbol = make_symbol(
      "hello",
      vec![make_declaration(
        make_js_doc(Some("Says hello.")),
        make_fn_decl(true),
      )],
    );
    let util_doc = make_document(make_js_doc(None), vec![util_symbol]);

    // mod.ts: `export { hello } from "./util.ts"` — a Reference with no docs.
    let reexport_symbol = make_symbol(
      "hello",
      vec![make_declaration(
        make_js_doc(None),
        deno_doc::node::DeclarationDef::Reference(
          deno_doc::node::ReferenceDef {
            target: target_location,
          },
        ),
      )],
    );
    let mod_doc = make_document(make_js_doc(None), vec![reexport_symbol]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///util.ts").unwrap(),
      util_doc,
    );
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap(),
      mod_doc,
    );

    // Only the real declaration in util.ts counts, and it is documented.
    let pct = super::percentage_of_symbols_with_docs(&output);
    assert!(
      (pct - 1.0).abs() < f32::EPSILON,
      "Expected 100% but got {:.0}%",
      pct * 100.0,
    );
  }

  #[test]
  fn entrypoints_missing_docs_returns_export_names() {
    let doc_with = make_document(make_js_doc(Some("Module doc")), vec![]);
    let doc_without = make_document(make_js_doc(None), vec![]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap(),
      doc_with,
    );
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///utils.ts").unwrap(),
      doc_without,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      ".".to_string() => "./mod.ts".to_string(),
      "./utils".to_string() => "./utils.ts".to_string(),
    });

    let missing = super::entrypoints_missing_module_doc(
      &output,
      Some(deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap()),
      false,
      &exports,
    );

    assert_eq!(missing, vec!["./utils".to_string()]);
  }

  #[test]
  fn entrypoints_missing_docs_caps_list() {
    let mut output = indexmap::IndexMap::new();
    let mut exports_map = indexmap::IndexMap::new();
    for i in 0..(super::MAX_ENTRYPOINTS_WITHOUT_DOCS + 50) {
      output.insert(
        deno_ast::ModuleSpecifier::parse(&format!("file:///m{i}.ts")).unwrap(),
        make_document(make_js_doc(None), vec![]),
      );
      exports_map.insert(format!("./m{i}"), format!("./m{i}.ts"));
    }
    let exports = shared::models::ExportsMap::new(exports_map);

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert_eq!(missing.len(), super::MAX_ENTRYPOINTS_WITHOUT_DOCS);
  }

  #[test]
  fn entrypoints_missing_docs_skips_json() {
    let doc_without = make_document(make_js_doc(None), vec![]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///data.json").unwrap(),
      doc_without,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      "./data".to_string() => "./data.json".to_string(),
    });

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert!(missing.is_empty(), "JSON modules should be skipped");
  }

  #[test]
  fn entrypoints_missing_docs_allows_single_documented_symbol() {
    let private_symbol = make_symbol(
      "helper",
      vec![deno_doc::node::Declaration {
        location: make_location(),
        declaration_kind: deno_doc::node::DeclarationKind::Private,
        js_doc: make_js_doc(None),
        def: make_fn_decl(true),
      }],
    );
    let documented_export = make_symbol(
      "assert",
      vec![make_declaration(
        make_js_doc(Some("Asserts a condition.")),
        make_fn_decl(true),
      )],
    );
    let doc =
      make_document(make_js_doc(None), vec![private_symbol, documented_export]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///assert.ts").unwrap(),
      doc,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      "./assert".to_string() => "./assert.ts".to_string(),
    });

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert!(
      missing.is_empty(),
      "Single documented exported symbol should count as module doc, got: {:?}",
      missing
    );
  }

  #[test]
  fn entrypoints_missing_docs_requires_doc_on_single_symbol() {
    let undocumented_export = make_symbol(
      "assert",
      vec![make_declaration(make_js_doc(None), make_fn_decl(true))],
    );
    let doc = make_document(make_js_doc(None), vec![undocumented_export]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///assert.ts").unwrap(),
      doc,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      "./assert".to_string() => "./assert.ts".to_string(),
    });

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert_eq!(missing, vec!["./assert".to_string()]);
  }

  #[test]
  fn entrypoints_missing_docs_requires_module_doc_for_multiple_symbols() {
    let first = make_symbol(
      "foo",
      vec![make_declaration(
        make_js_doc(Some("Foo doc.")),
        make_fn_decl(true),
      )],
    );
    let second = make_symbol(
      "bar",
      vec![make_declaration(
        make_js_doc(Some("Bar doc.")),
        make_fn_decl(true),
      )],
    );
    let doc = make_document(make_js_doc(None), vec![first, second]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///mod.ts").unwrap(),
      doc,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      ".".to_string() => "./mod.ts".to_string(),
    });

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert_eq!(missing, vec![".".to_string()]);
  }

  #[test]
  fn entrypoints_missing_docs_allows_single_documented_reexport() {
    let target_location = deno_doc::Location {
      filename: "file:///internal.ts".into(),
      line: 1,
      col: 0,
      byte_index: 0,
    };

    let internal_symbol = make_symbol(
      "assert",
      vec![deno_doc::node::Declaration {
        location: target_location.clone(),
        declaration_kind: deno_doc::node::DeclarationKind::Export,
        js_doc: make_js_doc(Some("Asserts a condition.")),
        def: make_fn_decl(true),
      }],
    );
    let internal_doc =
      make_document(make_js_doc(Some("Internal")), vec![internal_symbol]);

    let reexport_symbol = make_symbol(
      "assert",
      vec![make_declaration(
        make_js_doc(None),
        deno_doc::node::DeclarationDef::Reference(
          deno_doc::node::ReferenceDef {
            target: target_location,
          },
        ),
      )],
    );
    let mod_doc = make_document(make_js_doc(None), vec![reexport_symbol]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///internal.ts").unwrap(),
      internal_doc,
    );
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///assert.ts").unwrap(),
      mod_doc,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      "./assert".to_string() => "./assert.ts".to_string(),
    });

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert!(
      missing.is_empty(),
      "Single documented re-exported symbol should count as module doc, got: {:?}",
      missing
    );
  }

  #[test]
  fn entrypoints_missing_docs_allows_single_documented_overloaded_fn() {
    let symbol = make_symbol(
      "func",
      vec![
        make_declaration(
          make_js_doc(Some("String variant.")),
          make_fn_decl(false),
        ),
        make_declaration(make_js_doc(None), make_fn_decl(true)),
      ],
    );
    let doc = make_document(make_js_doc(None), vec![symbol]);

    let mut output = indexmap::IndexMap::new();
    output.insert(
      deno_ast::ModuleSpecifier::parse("file:///func.ts").unwrap(),
      doc,
    );

    let exports = shared::models::ExportsMap::new(indexmap::indexmap! {
      "./func".to_string() => "./func.ts".to_string(),
    });

    let missing =
      super::entrypoints_missing_module_doc(&output, None, false, &exports);

    assert!(missing.is_empty());
  }
}
