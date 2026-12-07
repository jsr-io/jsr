// Copyright 2024 the JSR authors. All rights reserved. MIT license.

use deno_ast::DecoratorsTranspileOption;
use deno_ast::EmittedSourceText;
use deno_ast::JsxAutomaticOptions;
use deno_ast::JsxClassicOptions;
use deno_ast::JsxPrecompileOptions;
use deno_ast::JsxRuntime;
use deno_ast::MediaType;
use deno_ast::ParseParams;
use deno_ast::ParsedSource;
use deno_ast::SourceMapOption;
use deno_ast::TranspileModuleOptions;
use deno_ast::TranspileOptions;
use deno_ast::emit;
use deno_ast::oxc::allocator::Allocator;
use deno_ast::oxc::ast_visit::VisitMut;
use deno_graph::FastCheckTypeModule;
use url::Url;

use crate::import_transform::ImportRewriteTransformer;
use crate::specifiers::relative_import_specifier;

use super::specifiers::RewriteKind;
use super::specifiers::SpecifierRewriter;

/// Transpiles a module to JavaScript, returning the code and, if
/// `source_maps` is set, its source map.
///
/// This consumes the program of `source`: it is rewritten and transformed in
/// place.
pub fn transpile_to_js<'a>(
  allocator: &'a Allocator,
  source: &mut ParsedSource<'a>,
  specifier_rewriter: SpecifierRewriter,
  target_specifier: &Url,
  transpile_options: &TranspileOptions,
  source_maps: bool,
) -> Result<(Vec<u8>, Option<Vec<u8>>), anyhow::Error> {
  let basename = target_specifier.path().rsplit_once('/').unwrap().1;
  let emit_options = deno_ast::EmitOptions {
    source_map: source_map_option(source_maps),
    source_map_file: Some(basename.to_owned()),
    source_map_base: None,
    inline_sources: false,
    remove_comments: false,
    ascii_only: false,
  };

  let file_name =
    relative_import_specifier(target_specifier, source.specifier());

  let mut import_rewrite_transformer = ImportRewriteTransformer {
    allocator,
    specifier_rewriter,
    kind: RewriteKind::Source,
  };
  import_rewrite_transformer.visit_program(source.program_mut());

  let emitted = source.transpile(
    allocator,
    transpile_options,
    &TranspileModuleOptions::default(),
    &emit_options,
  )?;
  finish_emit(emitted, basename, &file_name)
}

/// Emits the declarations of a module, returning the code and, if
/// `source_maps` is set, its source map.
pub fn transpile_to_dts(
  source_specifier: &Url,
  fast_check_module: &FastCheckTypeModule,
  specifier_rewriter: SpecifierRewriter,
  target_specifier: &Url,
  source_maps: bool,
) -> Result<(Vec<u8>, Option<Vec<u8>>), anyhow::Error> {
  let dts = fast_check_module.dts.as_ref().unwrap();

  let basename = target_specifier.path().rsplit_once('/').unwrap().1;
  let emit_options = deno_ast::EmitOptions {
    source_map: source_map_option(source_maps),
    source_map_file: Some(basename.to_owned()),
    source_map_base: None,
    inline_sources: false,
    remove_comments: false,
    ascii_only: false,
  };

  let file_name = relative_import_specifier(target_specifier, source_specifier);

  // deno_graph only hands out the emitted text of the declaration file, so
  // parse it again to rewrite the specifiers in it.
  let allocator = Allocator::default();
  let text: std::sync::Arc<str> = dts.program_text.as_str().into();
  let mut parsed = deno_ast::parse_module(
    &allocator,
    ParseParams {
      specifier: target_specifier.clone(),
      text: text.clone(),
      media_type: MediaType::Dts,
      capture_tokens: false,
      scope_analysis: false,
      maybe_source_type: None,
    },
  )?;

  let mut import_rewrite_transformer = ImportRewriteTransformer {
    allocator: &allocator,
    specifier_rewriter,
    kind: RewriteKind::Declaration,
  };
  import_rewrite_transformer.visit_program(parsed.program_mut());

  let emitted = emit(parsed.program(), &text, &file_name, &emit_options)?;
  finish_emit(emitted, basename, &file_name)
}

fn source_map_option(source_maps: bool) -> SourceMapOption {
  if source_maps {
    SourceMapOption::Separate
  } else {
    SourceMapOption::None
  }
}

fn finish_emit(
  emitted: EmittedSourceText,
  basename: &str,
  file_name: &str,
) -> Result<(Vec<u8>, Option<Vec<u8>>), anyhow::Error> {
  let EmittedSourceText { text, source_map } = emitted;
  // deno_ast names the source after the module specifier (or the path passed
  // to `emit`); the tarball refers to it relative to the emitted file.
  let source_map = source_map
    .map(|source_map| -> Result<String, anyhow::Error> {
      let mut map: serde_json::Value = serde_json::from_str(&source_map)?;
      if let Some(obj) = map.as_object_mut() {
        obj.insert(
          "sources".to_string(),
          serde_json::Value::Array(vec![file_name.into()]),
        );
      }
      Ok(serde_json::to_string(&map)?)
    })
    .transpose()?;
  let mut source = text.into_bytes();

  if let Some(last) = source.last()
    && *last != b'\n'
  {
    source.push(b'\n');
  }

  if source_map.is_some() {
    source
      .extend(format!("//# sourceMappingURL={}.map", basename).into_bytes());
  }

  Ok((source, source_map.map(String::into_bytes)))
}

/// Creates the transpile options for a package from the `compilerOptions` of
/// its config file. Without them, JSX uses the classic runtime with
/// `React.createElement`, and decorators are ECMAScript decorators.
pub fn transpile_options_from_compiler_options(
  compiler_options: Option<&serde_json::Value>,
) -> TranspileOptions {
  let get_str = |key: &str| -> Option<String> {
    compiler_options?.get(key)?.as_str().map(|s| s.to_string())
  };
  let get_bool = |key: &str| -> bool {
    compiler_options
      .and_then(|options| options.get(key))
      .and_then(|value| value.as_bool())
      .unwrap_or(false)
  };

  let jsx_import_source = get_str("jsxImportSource");
  let jsx = match get_str("jsx").as_deref() {
    Some("react-jsx") => Some(JsxRuntime::Automatic(JsxAutomaticOptions {
      development: false,
      import_source: jsx_import_source,
    })),
    Some("react-jsxdev") => Some(JsxRuntime::Automatic(JsxAutomaticOptions {
      development: true,
      import_source: jsx_import_source,
    })),
    Some("precompile") => Some(JsxRuntime::Precompile(JsxPrecompileOptions {
      automatic: JsxAutomaticOptions {
        development: false,
        import_source: jsx_import_source,
      },
      skip_elements: None,
      dynamic_props: None,
    })),
    _ => {
      let default = JsxClassicOptions::default();
      Some(JsxRuntime::Classic(JsxClassicOptions {
        factory: get_str("jsxFactory").unwrap_or(default.factory),
        fragment_factory: get_str("jsxFragmentFactory")
          .unwrap_or(default.fragment_factory),
      }))
    }
  };

  let decorators = if get_bool("experimentalDecorators") {
    DecoratorsTranspileOption::LegacyTypeScript {
      emit_metadata: get_bool("emitDecoratorMetadata"),
    }
  } else {
    DecoratorsTranspileOption::Ecma
  };

  TranspileOptions {
    jsx,
    decorators,
    ..Default::default()
  }
}
