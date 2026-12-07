// Copyright 2024 the JSR authors. All rights reserved. MIT license.
//! Pieces for building a `deno_graph` module graph of a package's own files:
//! used by the publish analysis in the tasks crate and by the api's
//! dependency tree endpoint.

use deno_ast::ParsedSource;
use deno_graph::ast::DefaultEsParser;

pub use jsr_npm_tarball::JsrResolver;
pub use jsr_npm_tarball::PassthroughJsrUrlProvider;

#[derive(Default)]
pub struct ModuleParser(DefaultEsParser);

impl deno_graph::ast::EsParser for ModuleParser {
  fn parse_program<'a>(
    &self,
    allocator: &'a deno_ast::oxc::allocator::Allocator,
    options: deno_graph::ast::ParseOptions,
  ) -> Result<ParsedSource<'a>, deno_ast::ParseDiagnostic> {
    let source = self.0.parse_program(allocator, options)?;
    if let Some(err) = source.diagnostics().first() {
      return Err(err.clone());
    }
    Ok(source)
  }
}
