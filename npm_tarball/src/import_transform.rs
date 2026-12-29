// Copyright 2024 the JSR authors. All rights reserved. MIT license.
use std::ops::Range;

use deno_ast::oxc::allocator::Allocator;
use deno_ast::oxc::ast::ast::Argument;
use deno_ast::oxc::ast::ast::CallExpression;
use deno_ast::oxc::ast::ast::ExportAllDeclaration;
use deno_ast::oxc::ast::ast::ExportFromDeclaration;
use deno_ast::oxc::ast::ast::Expression;
use deno_ast::oxc::ast::ast::ImportDeclaration;
use deno_ast::oxc::ast::ast::ImportExpression;
use deno_ast::oxc::ast::ast::StringLiteral;
use deno_ast::oxc::ast::ast::TSImportType;
use deno_ast::oxc::ast_visit::Visit;
use deno_ast::oxc::ast_visit::VisitMut;
use deno_ast::oxc::ast_visit::walk;
use deno_ast::oxc::ast_visit::walk_mut;
use deno_ast::oxc::str::JSStr;
use deno_ast::oxc::str::Str;

use super::specifiers::RewriteKind;
use super::specifiers::SpecifierRewriter;
use super::specifiers::rewrite_template_prefix;

pub struct ImportRewriteTransformer<'a, 'r> {
  pub allocator: &'a Allocator,
  pub specifier_rewriter: SpecifierRewriter<'r>,
  pub kind: RewriteKind,
}

impl<'a> ImportRewriteTransformer<'a, '_> {
  /// Replaces the value of a string literal, keeping its span. The raw text
  /// is dropped so that the new value is what gets emitted.
  fn set_value(&self, lit: &mut StringLiteral<'a>, value: &str) {
    lit.value = JSStr::from_str_in(value, &self.allocator);
    lit.raw = None;
  }

  fn rewrite_lit(&self, lit: &mut StringLiteral<'a>, kind: RewriteKind) {
    if let Some(value) = lit.value.as_str()
      && let Some(remapped) = self.specifier_rewriter.rewrite(value, kind)
    {
      self.set_value(lit, &remapped);
    }
  }
}

impl<'a> VisitMut<'a> for ImportRewriteTransformer<'a, '_> {
  fn visit_import_declaration(&mut self, node: &mut ImportDeclaration<'a>) {
    walk_mut::walk_import_declaration(self, node);
    self.rewrite_lit(&mut node.source, self.kind);
  }

  // `export { a } from "..."`
  fn visit_export_from_declaration(
    &mut self,
    node: &mut ExportFromDeclaration<'a>,
  ) {
    walk_mut::walk_export_from_declaration(self, node);
    self.rewrite_lit(&mut node.source, self.kind);
  }

  fn visit_export_all_declaration(
    &mut self,
    node: &mut ExportAllDeclaration<'a>,
  ) {
    walk_mut::walk_export_all_declaration(self, node);
    self.rewrite_lit(&mut node.source, self.kind);
  }

  fn visit_ts_import_type(&mut self, node: &mut TSImportType<'a>) {
    walk_mut::walk_ts_import_type(self, node);
    self.rewrite_lit(&mut node.source, RewriteKind::Declaration);
  }

  // swc represented `import("...")` as a call expression with an `Import`
  // callee; oxc has a dedicated node for it.
  fn visit_import_expression(&mut self, node: &mut ImportExpression<'a>) {
    walk_mut::walk_import_expression(self, node);
    match &mut node.source {
      Expression::StringLiteral(lit) => self.rewrite_lit(lit, self.kind),
      // `import(`jsr:@std/path@^1/${name}`)`: rewrite the static prefix. A
      // template without expressions is rewritten like a string.
      Expression::TemplateLiteral(tpl) => {
        let has_expressions = !tpl.expressions.is_empty();
        if let Some(quasi) = tpl.quasis.first_mut()
          && let Some(value) = quasi.value.cooked.and_then(|c| c.as_str())
        {
          let rewritten = if has_expressions {
            rewrite_template_prefix(value)
          } else {
            self.specifier_rewriter.rewrite(value, self.kind)
          };
          if let Some(rewritten) = rewritten {
            quasi.value.raw = Str::from_str_in(&rewritten, &self.allocator);
            quasi.value.cooked =
              Some(JSStr::from_str_in(&rewritten, &self.allocator));
          }
        }
      }
      _ => {}
    }
  }

  fn visit_call_expression(&mut self, node: &mut CallExpression<'a>) {
    walk_mut::walk_call_expression(self, node);

    if import_meta_resolve_arg(node).is_some()
      && let Some(Argument::StringLiteral(lit)) = node.arguments.first_mut()
      && let Some(value) = lit.value.as_str()
      && let Some(rewritten) = self.specifier_rewriter.rewrite_unanalyzed(value)
    {
      self.set_value(lit, &rewritten);
    }
  }
}

/// Returns the string argument of an `import.meta.resolve("...")` call.
fn import_meta_resolve_arg<'b, 'a>(
  node: &'b CallExpression<'a>,
) -> Option<&'b StringLiteral<'a>> {
  if node.arguments.len() == 1
    && let Some(Argument::StringLiteral(lit)) = node.arguments.first()
    && !node.optional
    && let Expression::StaticMemberExpression(member) = &node.callee
    && !member.optional
    && matches!(member.object, Expression::ImportMeta(_))
    && member.property.name == "resolve"
  {
    Some(lit)
  } else {
    None
  }
}

/// Collects the string arguments of `import.meta.resolve()` calls, which
/// deno_graph doesn't analyze as dependencies.
#[derive(Default)]
pub struct ImportMetaResolveCollector {
  /// The byte range of the string literal, including its quotes, and its
  /// value.
  pub specifiers: Vec<(Range<usize>, String)>,
}

impl<'a> Visit<'a> for ImportMetaResolveCollector {
  fn visit_call_expression(&mut self, node: &CallExpression<'a>) {
    walk::walk_call_expression(self, node);

    if let Some(lit) = import_meta_resolve_arg(node)
      && let Some(value) = lit.value.as_str()
    {
      self.specifiers.push((
        lit.span.start as usize..lit.span.end as usize,
        value.to_string(),
      ));
    }
  }
}
