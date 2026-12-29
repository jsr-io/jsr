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
use deno_ast::TextChange;
use deno_ast::apply_text_changes;
use deno_ast::emit;
use deno_ast::oxc::allocator::Allocator;
use deno_ast::oxc::ast::ast::Comment;
use deno_ast::oxc::ast_visit::VisitMut;
use deno_ast::oxc::sourcemap::SourceMap;
use deno_graph::FastCheckTypeModule;
use url::Url;

use crate::import_transform::ImportRewriteTransformer;
use crate::specifiers::relative_import_specifier;
use crate::specifiers::rewrite_jsx_import_source_pragmas;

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
  fn parse<'a>(
    allocator: &'a Allocator,
    specifier: &Url,
    text: &std::sync::Arc<str>,
  ) -> Result<ParsedSource<'a>, deno_ast::ParseDiagnostic> {
    deno_ast::parse_module(
      allocator,
      ParseParams {
        specifier: specifier.clone(),
        text: text.clone(),
        media_type: MediaType::Dts,
        capture_tokens: false,
        scope_analysis: false,
        maybe_source_type: None,
      },
    )
  }
  let mut text: std::sync::Arc<str> = dts.program_text.as_str().into();
  if text.contains(JSX_IMPORT_SOURCE_PRAGMA) {
    let allocator = Allocator::default();
    let parsed = parse(&allocator, target_specifier, &text)?;
    if let Some(rewritten) =
      rewrite_jsx_import_source_comments(&parsed.program().comments, &text)
    {
      text = rewritten.into();
    }
  }
  let allocator = Allocator::default();
  let mut parsed = parse(&allocator, target_specifier, &text)?;

  let mut import_rewrite_transformer = ImportRewriteTransformer {
    allocator: &allocator,
    specifier_rewriter,
    kind: RewriteKind::Declaration,
  };
  import_rewrite_transformer.visit_program(parsed.program_mut());

  let mut emitted = emit(parsed.program(), &text, &file_name, &emit_options)?;
  // The map from `emit` points into `dts.program_text`. Compose it with the
  // map deno_graph made from `program_text` to the original module, so the
  // declaration map points into the original source.
  if let Some(source_map) = emitted.source_map.take() {
    emitted.source_map =
      Some(compose_source_maps(&source_map, &dts.source_map)?);
  }
  finish_emit(emitted, basename, &file_name)
}

/// Cheap check for whether a text may contain a pragma that
/// [`rewrite_jsx_import_source_comments`] rewrites.
pub const JSX_IMPORT_SOURCE_PRAGMA: &str = "@jsxImportSource";

/// Rewrites the `jsr:` and `npm:` specifiers of `@jsxImportSource` and
/// `@jsxImportSourceTypes` pragmas in the given comments of `text`, returning
/// the new text if anything changed.
///
/// oxc emits comments straight from the source text (and reads the JSX import
/// source from it), so the pragmas have to be rewritten in the text itself,
/// which then has to be parsed again.
pub fn rewrite_jsx_import_source_comments(
  comments: &[Comment],
  text: &str,
) -> Option<String> {
  let text_changes = comments
    .iter()
    .filter_map(|comment| {
      let span = comment.content_span();
      let range = span.start as usize..span.end as usize;
      let new_text =
        rewrite_jsx_import_source_pragmas(text.get(range.clone())?)?;
      Some(TextChange { range, new_text })
    })
    .collect::<Vec<_>>();
  if text_changes.is_empty() {
    None
  } else {
    Some(apply_text_changes(text, text_changes))
  }
}

/// Composes `generated` (a map from the emitted code to some intermediate
/// code) with `input` (a map from that intermediate code to the original
/// code), returning a map from the emitted code to the original code.
fn compose_source_maps(
  generated: &str,
  input: &str,
) -> Result<String, anyhow::Error> {
  let generated = SourceMap::from_json_string(generated)?;
  let input = SourceMap::from_json_string(input)?;
  Ok(generated.compose(input).to_json_string())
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

#[cfg(test)]
mod tests {
  use deno_ast::oxc::sourcemap::SourceMap;
  use deno_ast::oxc::sourcemap::SourceMapBuilder;

  use super::compose_source_maps;

  fn map(tokens: &[(u32, u32, u32, u32)], source: &str) -> String {
    let mut builder = SourceMapBuilder::default();
    let source_id = builder.add_source_and_content(source, "");
    for &(dst_line, dst_col, src_line, src_col) in tokens {
      builder.add_token(
        dst_line,
        dst_col,
        src_line,
        src_col,
        Some(source_id),
        None,
      );
    }
    builder.into_sourcemap().to_json_string()
  }

  #[test]
  fn composes_dts_map_with_fast_check_map() {
    // `emit` output -> `program_text` (columns shift on line 0, as when a
    // specifier is rewritten).
    let generated = map(&[(0, 0, 0, 0), (0, 30, 0, 27), (1, 0, 1, 0)], "a");
    // `program_text` -> original module (lines move, as when statements
    // without declarations are removed).
    let input = map(&[(0, 0, 2, 0), (0, 27, 2, 40), (1, 0, 7, 0)], "mod.ts");
    let composed = compose_source_maps(&generated, &input).unwrap();
    let composed = SourceMap::from_json_string(&composed).unwrap();
    assert_eq!(
      composed.get_sources().collect::<Vec<_>>(),
      vec![Some("mod.ts")]
    );
    let tokens = composed
      .get_tokens()
      .map(|t| {
        (
          t.get_dst_line(),
          t.get_dst_col(),
          t.get_src_line(),
          t.get_src_col(),
        )
      })
      .collect::<Vec<_>>();
    assert_eq!(tokens, vec![(0, 0, 2, 0), (0, 30, 2, 40), (1, 0, 7, 0)]);
  }
}
