// Copyright 2024 the JSR authors. All rights reserved. MIT license.
//! Pieces for building a `deno_graph` module graph of a package's own files:
//! used by the publish analysis in the tasks crate and by the api's
//! dependency tree endpoint.

use deno_ast::ParsedSource;
use deno_ast::swc::ast::*;
use deno_ast::swc::ecma_visit::VisitMut;
use deno_ast::swc::ecma_visit::VisitMutWith;

pub use jsr_npm_tarball::JsrResolver;
pub use jsr_npm_tarball::PassthroughJsrUrlProvider;

#[derive(Default)]
pub struct ModuleParser;

impl deno_graph::ast::EsParser for ModuleParser {
  fn parse_program(
    &self,
    options: deno_graph::ast::ParseOptions,
  ) -> Result<ParsedSource, deno_ast::ParseDiagnostic> {
    let source = deno_ast::parse_program_with_post_process(
      deno_ast::ParseParams {
        specifier: options.specifier.clone(),
        text: options.source,
        media_type: options.media_type,
        capture_tokens: options.scope_analysis,
        scope_analysis: options.scope_analysis,
        maybe_syntax: None,
      },
      |mut program, _| {
        program.visit_mut_with(&mut ShrinkVecs);
        program
      },
    )?;
    if let Some(err) = source.diagnostics().first() {
      return Err(err.clone());
    }
    Ok(source)
  }
}

struct ShrinkVecs;

impl VisitMut for ShrinkVecs {
  fn visit_mut_class_members(&mut self, node: &mut Vec<ClassMember>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_decorators(&mut self, node: &mut Vec<Decorator>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_export_specifiers(&mut self, node: &mut Vec<ExportSpecifier>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_expr_or_spreads(&mut self, node: &mut Vec<ExprOrSpread>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_exprs(&mut self, node: &mut Vec<Box<Expr>>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_import_specifiers(&mut self, node: &mut Vec<ImportSpecifier>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_import_with_items(&mut self, node: &mut Vec<ImportWithItem>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_jsx_attr_or_spreads(&mut self, node: &mut Vec<JSXAttrOrSpread>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_jsx_element_childs(&mut self, node: &mut Vec<JSXElementChild>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_module_items(&mut self, node: &mut Vec<ModuleItem>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_object_pat_props(&mut self, node: &mut Vec<ObjectPatProp>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_opt_vec_expr_or_spreads(
    &mut self,
    node: &mut Vec<Option<ExprOrSpread>>,
  ) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_opt_vec_pats(&mut self, node: &mut Vec<Option<Pat>>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_param_or_ts_param_props(
    &mut self,
    node: &mut Vec<ParamOrTsParamProp>,
  ) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_params(&mut self, node: &mut Vec<Param>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_pats(&mut self, node: &mut Vec<Pat>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_prop_or_spreads(&mut self, node: &mut Vec<PropOrSpread>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_stmts(&mut self, node: &mut Vec<Stmt>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_switch_cases(&mut self, node: &mut Vec<SwitchCase>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_tpl_elements(&mut self, node: &mut Vec<TplElement>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_enum_members(&mut self, node: &mut Vec<TsEnumMember>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_expr_with_type_argss(
    &mut self,
    node: &mut Vec<TsExprWithTypeArgs>,
  ) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_fn_params(&mut self, node: &mut Vec<TsFnParam>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_tuple_elements(&mut self, node: &mut Vec<TsTupleElement>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_type_elements(&mut self, node: &mut Vec<TsTypeElement>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_type_params(&mut self, node: &mut Vec<TsTypeParam>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_ts_types(&mut self, node: &mut Vec<Box<TsType>>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
  fn visit_mut_var_declarators(&mut self, node: &mut Vec<VarDeclarator>) {
    node.shrink_to_fit();
    node.visit_mut_children_with(self);
  }
}
