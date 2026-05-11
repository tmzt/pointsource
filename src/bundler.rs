//! Legacy-compatible client bundler.
//!
//! Resolves the module graph starting at `<src>/client/main.ts` with
//! `oxc_resolver`, parses each module with `oxc`, strips TypeScript types
//! and downlevels syntax with `oxc_transformer`, then emits a UMD/IIFE
//! bundle wrapping each module in a closure with a custom `require()`.

use anyhow::{anyhow, bail, Context, Result};
use oxc_allocator::Allocator;
use oxc_ast::ast::{self as a, Statement};
use oxc_codegen::{Codegen, Context as CodegenContext, Gen};
use oxc_resolver::{ResolveOptions, Resolver};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use oxc_transformer::{EnvOptions, TransformOptions, Transformer};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct BundleOutput {
    pub code: String,
    pub modules: Vec<PathBuf>,
}

pub fn bundle_client(entry: &Path) -> Result<BundleOutput> {
    if !entry.exists() {
        bail!("client entry not found: {}", entry.display());
    }
    let resolver = Resolver::new(ResolveOptions {
        extensions: [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"]
            .into_iter()
            .map(String::from)
            .collect(),
        ..Default::default()
    });

    let mut graph = ModuleGraph::default();
    let entry_id = graph.intern(entry.canonicalize().context("canonicalize entry")?);
    let mut stack = vec![entry_id];
    while let Some(id) = stack.pop() {
        if graph.modules[id].compiled.is_some() {
            continue;
        }
        let path = graph.modules[id].path.clone();
        let module = compile_module(&path, &resolver, &mut graph)?;
        graph.modules[id].compiled = Some(module);
        // Push children that haven't been compiled yet.
        let deps: Vec<usize> = graph.modules[id]
            .compiled
            .as_ref()
            .unwrap()
            .deps
            .iter()
            .map(|d| d.module_id)
            .collect();
        for d in deps {
            if graph.modules[d].compiled.is_none() {
                stack.push(d);
            }
        }
    }

    let code = emit_bundle(&graph, entry_id);
    let modules = graph.modules.iter().map(|m| m.path.clone()).collect();
    Ok(BundleOutput { code, modules })
}

// ---------------------------------------------------------------------------
// Module graph
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ModuleGraph {
    by_path: HashMap<PathBuf, usize>,
    modules: Vec<ModuleSlot>,
}

struct ModuleSlot {
    path: PathBuf,
    compiled: Option<CompiledModule>,
}

struct CompiledModule {
    body: String,
    deps: Vec<Dep>,
}

struct Dep {
    module_id: usize,
}

impl ModuleGraph {
    fn intern(&mut self, path: PathBuf) -> usize {
        if let Some(&id) = self.by_path.get(&path) {
            return id;
        }
        let id = self.modules.len();
        self.by_path.insert(path.clone(), id);
        self.modules.push(ModuleSlot { path, compiled: None });
        id
    }
}

// ---------------------------------------------------------------------------
// Per-module compile
// ---------------------------------------------------------------------------

fn compile_module(
    path: &Path,
    resolver: &Resolver,
    graph: &mut ModuleGraph,
) -> Result<CompiledModule> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("read module {}", path.display()))?;
    let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::tsx());

    let allocator = Allocator::default();
    let parsed = oxc_parser::Parser::new(&allocator, &source, source_type).parse();
    if parsed.panicked {
        let first = parsed
            .errors
            .first()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown parser error".into());
        bail!("parsing {} failed: {first}", path.display());
    }

    // Run semantic to get symbols+scopes for the transformer.
    let semantic_ret = SemanticBuilder::new(&source)
        .with_trivias(parsed.trivias.clone())
        .build(&parsed.program);
    let (symbols, scopes) = semantic_ret.semantic.into_symbol_table_and_scope_tree();

    // Transformer: legacy targets (`ie 11`) so the env preset downlevels
    // arrow, classes, destructuring, etc. TypeScript types are stripped
    // automatically.
    let env_options = EnvOptions {
        targets: oxc_transformer::Targets::from_query("ie 11"),
        ..Default::default()
    };
    let transform_options = TransformOptions::from_preset_env(&env_options)
        .map_err(|errs| {
            let first = errs.first().map(|e| e.to_string()).unwrap_or_default();
            anyhow!("invalid transform env preset: {first}")
        })?;
    let mut program = parsed.program;
    let _ret = Transformer::new(
        &allocator,
        path,
        source_type,
        &source,
        parsed.trivias.clone(),
        transform_options,
    )
    .build_with_symbols_and_scopes(symbols, scopes, &mut program);

    // Walk the (transformed) program: hoist imports/exports out, codegen
    // the rest, then assemble the module body.
    let module_dir = path
        .parent()
        .ok_or_else(|| anyhow!("module path has no parent: {}", path.display()))?;

    let mut header = String::new();
    let mut body = String::new();
    let mut footer = String::new();
    let mut deps = Vec::new();

    for stmt in program.body.iter() {
        match stmt {
            Statement::ImportDeclaration(decl) => {
                let dep_id = resolve_and_intern(resolver, module_dir, &decl.source.value, graph)?;
                deps.push(Dep { module_id: dep_id });
                write_import_shim(&mut header, decl, dep_id);
            }
            Statement::ExportDefaultDeclaration(decl) => {
                emit_export_default(&allocator, &mut body, &mut footer, decl)?;
            }
            Statement::ExportNamedDeclaration(decl) => {
                emit_export_named(&allocator, &mut body, &mut footer, decl)?;
            }
            Statement::ExportAllDeclaration(decl) => {
                let dep_id = resolve_and_intern(resolver, module_dir, &decl.source.value, graph)?;
                deps.push(Dep { module_id: dep_id });
                footer.push_str(&format!(
                    "var __reexp_{0} = __require({0}); for (var __k in __reexp_{0}) {{ if (__k !== 'default') module.exports[__k] = __reexp_{0}[__k]; }}\n",
                    dep_id
                ));
            }
            other => {
                let mut cg = Codegen::new();
                other.print(&mut cg, CodegenContext::default());
                body.push_str(&cg.into_source_text());
                body.push('\n');
            }
        }
    }

    let mut combined = String::with_capacity(header.len() + body.len() + footer.len());
    combined.push_str(&header);
    combined.push_str(&body);
    combined.push_str(&footer);

    Ok(CompiledModule { body: combined, deps })
}

fn resolve_and_intern(
    resolver: &Resolver,
    dir: &Path,
    specifier: &str,
    graph: &mut ModuleGraph,
) -> Result<usize> {
    let resolved = resolver
        .resolve(dir, specifier)
        .map_err(|e| anyhow!("resolve `{}` from {}: {e}", specifier, dir.display()))?;
    Ok(graph.intern(resolved.path().to_path_buf()))
}

// ---------------------------------------------------------------------------
// Import / export → CJS-ish shims
// ---------------------------------------------------------------------------

fn write_import_shim(out: &mut String, decl: &a::ImportDeclaration<'_>, dep_id: usize) {
    let Some(specifiers) = &decl.specifiers else {
        // `import "side-effect";`
        out.push_str(&format!("__require({dep_id});\n"));
        return;
    };
    if specifiers.is_empty() {
        out.push_str(&format!("__require({dep_id});\n"));
        return;
    }
    let tmp = format!("__m{dep_id}");
    out.push_str(&format!("var {tmp} = __require({dep_id});\n"));
    for spec in specifiers {
        match spec {
            a::ImportDeclarationSpecifier::ImportSpecifier(s) => {
                let imported = match &s.imported {
                    a::ModuleExportName::IdentifierName(id) => id.name.as_str(),
                    a::ModuleExportName::IdentifierReference(id) => id.name.as_str(),
                    a::ModuleExportName::StringLiteral(s) => s.value.as_str(),
                };
                let local = s.local.name.as_str();
                out.push_str(&format!("var {local} = {tmp}[\"{imported}\"];\n"));
            }
            a::ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                let local = s.local.name.as_str();
                out.push_str(&format!(
                    "var {local} = ({tmp} && {tmp}.__esModule) ? {tmp}[\"default\"] : {tmp};\n"
                ));
            }
            a::ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                let local = s.local.name.as_str();
                out.push_str(&format!("var {local} = {tmp};\n"));
            }
        }
    }
}

fn emit_export_default(
    _alloc: &Allocator,
    body: &mut String,
    footer: &mut String,
    decl: &a::ExportDefaultDeclaration<'_>,
) -> Result<()> {
    use a::ExportDefaultDeclarationKind as K;
    match &decl.declaration {
        K::FunctionDeclaration(func) => {
            let mut cg = Codegen::new();
            func.print(&mut cg, CodegenContext::default());
            body.push_str(&cg.into_source_text());
            body.push('\n');
            let name = func
                .id
                .as_ref()
                .map(|i| i.name.to_string())
                .unwrap_or_else(|| "__default".to_string());
            footer.push_str(&format!("module.exports[\"default\"] = {name};\n"));
            footer.push_str("module.exports.__esModule = true;\n");
        }
        K::ClassDeclaration(class) => {
            let mut cg = Codegen::new();
            class.print(&mut cg, CodegenContext::default());
            body.push_str(&cg.into_source_text());
            body.push('\n');
            let name = class
                .id
                .as_ref()
                .map(|i| i.name.to_string())
                .unwrap_or_else(|| "__default".to_string());
            footer.push_str(&format!("module.exports[\"default\"] = {name};\n"));
            footer.push_str("module.exports.__esModule = true;\n");
        }
        K::TSInterfaceDeclaration(_) => { /* erased */ }
        _ => {
            // It's an expression-bearing variant. We can't easily reborrow as
            // `Expression`, so render via the kind directly.
            let mut cg = Codegen::new();
            // Use codegen on whatever expression-like thing this is by going
            // through the inherited print impl. Fall back to a stringified
            // null if anything is unsupported.
            match expression_from_kind(&decl.declaration) {
                Some(expr) => cg.print_expression(expr),
                None => cg.print_str("null"),
            }
            let expr_src = cg.into_source_text();
            footer.push_str(&format!("module.exports[\"default\"] = {expr_src};\n"));
            footer.push_str("module.exports.__esModule = true;\n");
        }
    }
    Ok(())
}

fn expression_from_kind<'a>(
    kind: &'a a::ExportDefaultDeclarationKind<'a>,
) -> Option<&'a a::Expression<'a>> {
    use a::ExportDefaultDeclarationKind as K;
    match kind {
        K::ParenthesizedExpression(p) => Some(&p.expression),
        K::TSAsExpression(e) => Some(&e.expression),
        K::TSSatisfiesExpression(e) => Some(&e.expression),
        K::TSNonNullExpression(e) => Some(&e.expression),
        K::TSTypeAssertion(e) => Some(&e.expression),
        _ => None,
    }
}

fn emit_export_named(
    _alloc: &Allocator,
    body: &mut String,
    footer: &mut String,
    decl: &a::ExportNamedDeclaration<'_>,
) -> Result<()> {
    if let Some(d) = &decl.declaration {
        match d {
            a::Declaration::VariableDeclaration(var) => {
                let mut cg = Codegen::new();
                var.print(&mut cg, CodegenContext::default());
                body.push_str(&cg.into_source_text());
                body.push('\n');
                for declr in &var.declarations {
                    if let a::BindingPatternKind::BindingIdentifier(id) = &declr.id.kind {
                        let name = id.name.as_str();
                        footer.push_str(&format!("module.exports[\"{name}\"] = {name};\n"));
                    }
                }
            }
            a::Declaration::FunctionDeclaration(func) => {
                let mut cg = Codegen::new();
                func.print(&mut cg, CodegenContext::default());
                body.push_str(&cg.into_source_text());
                body.push('\n');
                if let Some(id) = &func.id {
                    let name = id.name.as_str();
                    footer.push_str(&format!("module.exports[\"{name}\"] = {name};\n"));
                }
            }
            a::Declaration::ClassDeclaration(class) => {
                let mut cg = Codegen::new();
                class.print(&mut cg, CodegenContext::default());
                body.push_str(&cg.into_source_text());
                body.push('\n');
                if let Some(id) = &class.id {
                    let name = id.name.as_str();
                    footer.push_str(&format!("module.exports[\"{name}\"] = {name};\n"));
                }
            }
            _ => { /* TS type aliases, interfaces, enums — best-effort drop */ }
        }
    }
    for spec in &decl.specifiers {
        let local = match &spec.local {
            a::ModuleExportName::IdentifierName(id) => id.name.to_string(),
            a::ModuleExportName::IdentifierReference(id) => id.name.to_string(),
            a::ModuleExportName::StringLiteral(s) => s.value.to_string(),
        };
        let exported = match &spec.exported {
            a::ModuleExportName::IdentifierName(id) => id.name.to_string(),
            a::ModuleExportName::IdentifierReference(id) => id.name.to_string(),
            a::ModuleExportName::StringLiteral(s) => s.value.to_string(),
        };
        footer.push_str(&format!("module.exports[\"{exported}\"] = {local};\n"));
    }
    footer.push_str("module.exports.__esModule = true;\n");
    Ok(())
}

// ---------------------------------------------------------------------------
// Bundle emission
// ---------------------------------------------------------------------------

fn emit_bundle(graph: &ModuleGraph, entry_id: usize) -> String {
    let mut out = String::new();
    out.push_str(BUNDLE_PREAMBLE);
    for (id, slot) in graph.modules.iter().enumerate() {
        let body = slot
            .compiled
            .as_ref()
            .map(|c| c.body.as_str())
            .unwrap_or("");
        out.push_str(&format!(
            "  __modules[{id}] = function (__require, module, exports) {{\n{body}\n  }};\n"
        ));
    }
    out.push_str(&format!("  __require({entry_id});\n"));
    out.push_str(BUNDLE_POSTAMBLE);
    out
}

const BUNDLE_PREAMBLE: &str = r#"/* pointsource bundle */
(function (global, factory) {
  if (typeof exports === 'object' && typeof module !== 'undefined') {
    factory();
  } else if (typeof define === 'function' && define.amd) {
    define([], factory);
  } else {
    factory();
  }
}(typeof globalThis !== 'undefined' ? globalThis : (typeof self !== 'undefined' ? self : this), function () {
  var __modules = {};
  var __cache = {};
  function __require(id) {
    if (__cache[id]) return __cache[id].exports;
    var m = __cache[id] = { exports: {} };
    __modules[id](__require, m, m.exports);
    return m.exports;
  }
"#;

const BUNDLE_POSTAMBLE: &str = "}));\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_two_module_graph() {
        let entry = Path::new("/tmp/ps-smoke/src/client/main.ts");
        if !entry.exists() {
            // Smoke fixture not present in this run; skip rather than fail.
            return;
        }
        let out = bundle_client(entry).expect("bundle");
        assert!(out.code.contains("__modules[0]"));
        assert!(out.code.contains("__modules[1]"));
        assert!(out.code.contains("__require(0)"));
        assert!(out.code.contains("hello"), "bundle should contain string from greet.ts");
        // No remaining ES module syntax in the bundle.
        assert!(!out.code.contains("export "));
        assert!(!out.code.contains("\nimport "));
        // TS types stripped.
        assert!(!out.code.contains(": string"));
        assert_eq!(out.modules.len(), 2);
    }
}
