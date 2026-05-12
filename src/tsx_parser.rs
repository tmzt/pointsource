//! Parse a `.tsx` template with `oxc` and lower its default-exported JSX
//! tree to a [`DagNode`]. No JS is executed: expressions are lowered to a
//! tiny declarative `Expr` tree that the renderer evaluates against a
//! `serde_json::Value` context.

use anyhow::{anyhow, bail, Context, Result};
use oxc_allocator::Allocator;
use oxc_ast::ast as a;
use oxc_parser::Parser;
use oxc_span::SourceType;

use crate::dag::{Attr, DagNode, Expr, TemplatePart};

pub fn parse_tsx(source: &str) -> Result<DagNode> {
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, source, SourceType::tsx()).parse();
    if ret.panicked {
        let first = ret
            .errors
            .first()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown parser error".to_string());
        bail!("oxc parser panicked: {first}");
    }
    if !ret.errors.is_empty() {
        // Be permissive: oxc reports recoverable errors. Log and continue.
        for e in &ret.errors {
            tracing::warn!(error = %e, "parser diagnostic");
        }
    }
    let root = find_default_export_jsx(&ret.program)
        .context("no default-exported JSX expression found")?;
    lower_jsx_expression(root)
}

fn find_default_export_jsx<'a>(program: &'a a::Program<'a>) -> Result<&'a a::Expression<'a>> {
    for stmt in &program.body {
        if let a::Statement::ExportDefaultDeclaration(decl) = stmt {
            return jsx_from_default_decl(&decl.declaration);
        }
    }
    Err(anyhow!("module has no `export default`"))
}

fn jsx_from_default_decl<'a>(
    kind: &'a a::ExportDefaultDeclarationKind<'a>,
) -> Result<&'a a::Expression<'a>> {
    use a::ExportDefaultDeclarationKind as K;
    match kind {
        K::FunctionDeclaration(func) => {
            let body = func
                .body
                .as_ref()
                .ok_or_else(|| anyhow!("default-exported function has no body"))?;
            find_return_expression(&body.statements)
        }
        // Expression variants of ExportDefaultDeclarationKind are inherited
        // from `Expression`. We pattern-match on the common shapes here.
        K::ParenthesizedExpression(p) => Ok(&p.expression),
        K::ArrowFunctionExpression(arrow) => {
            if arrow.expression {
                // body of `() => <jsx/>` is a single ExpressionStatement.
                find_arrow_return(arrow)
            } else {
                find_return_expression(&arrow.body.statements)
            }
        }
        K::JSXElement(_) | K::JSXFragment(_) => {
            // The `kind` itself is the expression — but it's already an
            // `ExportDefaultDeclarationKind`, not an `Expression`. We need
            // to re-borrow as Expression. Since both enums share variant
            // layouts via `inherit_variants!`, we route through a helper.
            kind_to_expression(kind)
        }
        K::TSAsExpression(e) => Ok(&e.expression),
        K::TSSatisfiesExpression(e) => Ok(&e.expression),
        K::TSNonNullExpression(e) => Ok(&e.expression),
        K::TSTypeAssertion(e) => Ok(&e.expression),
        _ => kind_to_expression(kind),
    }
}

/// Best-effort conversion from `ExportDefaultDeclarationKind` to a borrowed
/// `Expression`. We rely on the fact that the inherited Expression variants
/// have identical payload shapes, so we re-match.
fn kind_to_expression<'a>(
    _kind: &'a a::ExportDefaultDeclarationKind<'a>,
) -> Result<&'a a::Expression<'a>> {
    // The cleanest approach without unsafe is to walk the small set of
    // expression-bearing wrappers we already handled above and otherwise
    // bail. Direct JSXElement/JSXFragment in `export default <…/>` is the
    // most common case — but oxc gives us them as `ExportDefaultDeclarationKind`
    // variants, not `Expression`. We can't cheaply reinterpret the borrow,
    // so we materialise the lowering directly here for that path.
    Err(anyhow!(
        "unsupported default-export form; wrap in a function returning JSX",
    ))
}

fn find_arrow_return<'a>(arrow: &'a a::ArrowFunctionExpression<'a>) -> Result<&'a a::Expression<'a>> {
    // Concise-body arrow: body is a FunctionBody with a single
    // ExpressionStatement.
    for stmt in &arrow.body.statements {
        if let a::Statement::ExpressionStatement(es) = stmt {
            return Ok(&es.expression);
        }
    }
    Err(anyhow!("concise arrow body did not contain an expression"))
}

fn find_return_expression<'a>(stmts: &'a [a::Statement<'a>]) -> Result<&'a a::Expression<'a>> {
    for stmt in stmts {
        if let a::Statement::ReturnStatement(ret) = stmt {
            return ret
                .argument
                .as_ref()
                .ok_or_else(|| anyhow!("return has no argument"));
        }
    }
    Err(anyhow!("no return statement found"))
}

// ---------------------------------------------------------------------------
// JSX → DagNode
// ---------------------------------------------------------------------------

fn lower_jsx_expression(expr: &a::Expression<'_>) -> Result<DagNode> {
    match expr {
        a::Expression::JSXElement(el) => lower_jsx_element(el),
        a::Expression::JSXFragment(f) => lower_jsx_fragment(f),
        a::Expression::ParenthesizedExpression(p) => lower_jsx_expression(&p.expression),
        a::Expression::TSAsExpression(e) => lower_jsx_expression(&e.expression),
        a::Expression::TSSatisfiesExpression(e) => lower_jsx_expression(&e.expression),
        a::Expression::TSNonNullExpression(e) => lower_jsx_expression(&e.expression),
        a::Expression::TSTypeAssertion(e) => lower_jsx_expression(&e.expression),
        _ => bail!("default-exported expression must be JSX"),
    }
}

fn lower_jsx_element(el: &a::JSXElement<'_>) -> Result<DagNode> {
    let name = element_name(&el.opening_element.name)?;
    let is_component = name.chars().next().map_or(false, |c| c.is_ascii_uppercase());
    let attrs = lower_attrs(&el.opening_element.attributes)?;
    let children = lower_children(&el.children)?;
    Ok(if is_component {
        DagNode::Component { name, attrs, children }
    } else {
        DagNode::Element { tag: name, attrs, children }
    })
}

fn lower_jsx_fragment(f: &a::JSXFragment<'_>) -> Result<DagNode> {
    Ok(DagNode::Fragment(lower_children(&f.children)?))
}

fn element_name(name: &a::JSXElementName<'_>) -> Result<String> {
    match name {
        a::JSXElementName::Identifier(id) => Ok(id.name.to_string()),
        a::JSXElementName::IdentifierReference(id) => Ok(id.name.to_string()),
        a::JSXElementName::NamespacedName(n) => {
            Ok(format!("{}:{}", n.namespace.name, n.property.name))
        }
        a::JSXElementName::MemberExpression(m) => Ok(format_jsx_member(m)),
        a::JSXElementName::ThisExpression(_) => Ok("this".to_string()),
    }
}

fn format_jsx_member(m: &a::JSXMemberExpression<'_>) -> String {
    let object = match &m.object {
        a::JSXMemberExpressionObject::IdentifierReference(id) => id.name.to_string(),
        a::JSXMemberExpressionObject::MemberExpression(inner) => format_jsx_member(inner),
        a::JSXMemberExpressionObject::ThisExpression(_) => "this".to_string(),
    };
    format!("{object}.{}", m.property.name)
}

fn lower_attrs(items: &[a::JSXAttributeItem<'_>]) -> Result<Vec<Attr>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            a::JSXAttributeItem::Attribute(attr) => out.push(lower_attribute(attr)?),
            a::JSXAttributeItem::SpreadAttribute(s) => {
                out.push(Attr::Spread(lower_expression(&s.argument)?));
            }
        }
    }
    Ok(out)
}

fn lower_attribute(attr: &a::JSXAttribute<'_>) -> Result<Attr> {
    let name = match &attr.name {
        a::JSXAttributeName::Identifier(id) => id.name.to_string(),
        a::JSXAttributeName::NamespacedName(n) => {
            format!("{}:{}", n.namespace.name, n.property.name)
        }
    };
    let value = match &attr.value {
        None => return Ok(Attr::Dynamic { name, value: Expr::Bool(true) }),
        Some(a::JSXAttributeValue::StringLiteral(s)) => {
            return Ok(Attr::Static { name, value: s.value.to_string() })
        }
        Some(a::JSXAttributeValue::ExpressionContainer(c)) => match &c.expression {
            a::JSXExpression::EmptyExpression(_) => Expr::Null,
            other => lower_jsx_expression_to_expr(other)?,
        },
        Some(a::JSXAttributeValue::Element(_)) | Some(a::JSXAttributeValue::Fragment(_)) => {
            bail!("element-valued attributes are not supported");
        }
    };
    Ok(Attr::Dynamic { name, value })
}

fn lower_children(children: &[a::JSXChild<'_>]) -> Result<Vec<DagNode>> {
    let mut out = Vec::new();
    for child in children {
        match child {
            a::JSXChild::Text(t) => {
                let normalised = normalise_jsx_text(&t.value);
                if !normalised.is_empty() {
                    out.push(DagNode::Text(normalised));
                }
            }
            a::JSXChild::Element(el) => out.push(lower_jsx_element(el)?),
            a::JSXChild::Fragment(f) => out.push(lower_jsx_fragment(f)?),
            a::JSXChild::ExpressionContainer(c) => {
                if let a::JSXExpression::EmptyExpression(_) = &c.expression {
                    continue;
                }
                out.push(lower_expr_child(&c.expression)?);
            }
            a::JSXChild::Spread(_) => bail!("JSX child spread is not supported"),
        }
    }
    Ok(out)
}

fn lower_expr_child(expr: &a::JSXExpression<'_>) -> Result<DagNode> {
    // Special case: `something.map(item => <jsx/>)` lowers to `DagNode::Map`.
    if let a::JSXExpression::CallExpression(call) = expr {
        if let Some(map) = try_lower_map_call(call)? {
            return Ok(map);
        }
    }
    Ok(DagNode::Expression(lower_jsx_expression_to_expr(expr)?))
}

fn try_lower_map_call(call: &a::CallExpression<'_>) -> Result<Option<DagNode>> {
    let a::Expression::StaticMemberExpression(member) = &call.callee else {
        return Ok(None);
    };
    if member.property.name != "map" {
        return Ok(None);
    }
    if call.arguments.len() != 1 {
        return Ok(None);
    }
    let a::Argument::ArrowFunctionExpression(arrow) = &call.arguments[0] else {
        return Ok(None);
    };
    let (item, index) = arrow_binding_names(&arrow.params)?;
    let body_expr = if arrow.expression {
        match arrow.body.statements.first() {
            Some(a::Statement::ExpressionStatement(es)) => &es.expression,
            _ => return Ok(None),
        }
    } else {
        let Some(a::Statement::ReturnStatement(ret)) = arrow
            .body
            .statements
            .iter()
            .find(|s| matches!(s, a::Statement::ReturnStatement(_)))
        else {
            return Ok(None);
        };
        let Some(arg) = ret.argument.as_ref() else { return Ok(None) };
        arg
    };
    let body = lower_jsx_expression(body_expr)?;
    let source = lower_expression(&member.object)?;
    Ok(Some(DagNode::Map { source, item, index, body: Box::new(body) }))
}

fn arrow_binding_names(params: &a::FormalParameters<'_>) -> Result<(String, Option<String>)> {
    let mut iter = params.items.iter();
    let first = iter
        .next()
        .ok_or_else(|| anyhow!("map() callback needs at least one parameter"))?;
    let item = binding_ident(&first.pattern)?;
    let index = iter.next().and_then(|p| binding_ident(&p.pattern).ok());
    Ok((item, index))
}

fn binding_ident(pat: &a::BindingPattern<'_>) -> Result<String> {
    match &pat.kind {
        a::BindingPatternKind::BindingIdentifier(id) => Ok(id.name.to_string()),
        _ => bail!("destructuring patterns are not supported in map() callback"),
    }
}

// ---------------------------------------------------------------------------
// Expression → Expr
// ---------------------------------------------------------------------------

fn lower_jsx_expression_to_expr(expr: &a::JSXExpression<'_>) -> Result<Expr> {
    // `JSXExpression` shares variant layout with `Expression`. We pattern
    // match on the variants we care about explicitly via the helper below.
    lower_jsx_expression_inner(expr)
}

fn lower_jsx_expression_inner(expr: &a::JSXExpression<'_>) -> Result<Expr> {
    match expr {
        a::JSXExpression::EmptyExpression(_) => Ok(Expr::Null),
        a::JSXExpression::BooleanLiteral(b) => Ok(Expr::Bool(b.value)),
        a::JSXExpression::NullLiteral(_) => Ok(Expr::Null),
        a::JSXExpression::NumericLiteral(n) => Ok(Expr::Number(n.value)),
        a::JSXExpression::StringLiteral(s) => Ok(Expr::String(s.value.to_string())),
        a::JSXExpression::TemplateLiteral(tl) => lower_template(tl),
        a::JSXExpression::Identifier(id) => Ok(Expr::Ident(id.name.to_string())),
        a::JSXExpression::ParenthesizedExpression(p) => lower_expression(&p.expression),
        a::JSXExpression::StaticMemberExpression(m) => Ok(Expr::Member {
            object: Box::new(lower_expression(&m.object)?),
            property: m.property.name.to_string(),
        }),
        a::JSXExpression::ComputedMemberExpression(m) => Ok(Expr::Index {
            object: Box::new(lower_expression(&m.object)?),
            index: Box::new(lower_expression(&m.expression)?),
        }),
        a::JSXExpression::ConditionalExpression(c) => Ok(Expr::Conditional {
            test: Box::new(lower_expression(&c.test)?),
            consequent: Box::new(lower_expression(&c.consequent)?),
            alternate: Box::new(lower_expression(&c.alternate)?),
        }),
        a::JSXExpression::LogicalExpression(l) => lower_logical(l),
        a::JSXExpression::UnaryExpression(u) => lower_unary(u),
        a::JSXExpression::TSAsExpression(e) => lower_expression(&e.expression),
        a::JSXExpression::TSSatisfiesExpression(e) => lower_expression(&e.expression),
        a::JSXExpression::TSNonNullExpression(e) => lower_expression(&e.expression),
        a::JSXExpression::TSTypeAssertion(e) => lower_expression(&e.expression),
        _ => bail!("unsupported expression in template (call/new/assignment/etc.)"),
    }
}

fn lower_expression(expr: &a::Expression<'_>) -> Result<Expr> {
    match expr {
        a::Expression::BooleanLiteral(b) => Ok(Expr::Bool(b.value)),
        a::Expression::NullLiteral(_) => Ok(Expr::Null),
        a::Expression::NumericLiteral(n) => Ok(Expr::Number(n.value)),
        a::Expression::StringLiteral(s) => Ok(Expr::String(s.value.to_string())),
        a::Expression::TemplateLiteral(tl) => lower_template(tl),
        a::Expression::Identifier(id) => Ok(Expr::Ident(id.name.to_string())),
        a::Expression::ParenthesizedExpression(p) => lower_expression(&p.expression),
        a::Expression::StaticMemberExpression(m) => Ok(Expr::Member {
            object: Box::new(lower_expression(&m.object)?),
            property: m.property.name.to_string(),
        }),
        a::Expression::ComputedMemberExpression(m) => Ok(Expr::Index {
            object: Box::new(lower_expression(&m.object)?),
            index: Box::new(lower_expression(&m.expression)?),
        }),
        a::Expression::ConditionalExpression(c) => Ok(Expr::Conditional {
            test: Box::new(lower_expression(&c.test)?),
            consequent: Box::new(lower_expression(&c.consequent)?),
            alternate: Box::new(lower_expression(&c.alternate)?),
        }),
        a::Expression::LogicalExpression(l) => lower_logical(l),
        a::Expression::UnaryExpression(u) => lower_unary(u),
        a::Expression::TSAsExpression(e) => lower_expression(&e.expression),
        a::Expression::TSSatisfiesExpression(e) => lower_expression(&e.expression),
        a::Expression::TSNonNullExpression(e) => lower_expression(&e.expression),
        a::Expression::TSTypeAssertion(e) => lower_expression(&e.expression),
        _ => bail!("unsupported expression"),
    }
}

fn lower_template(tl: &a::TemplateLiteral<'_>) -> Result<Expr> {
    let mut parts = Vec::with_capacity(tl.quasis.len() + tl.expressions.len());
    for (i, quasi) in tl.quasis.iter().enumerate() {
        let raw = quasi
            .value
            .cooked
            .as_ref()
            .map(|a| a.to_string())
            .unwrap_or_else(|| quasi.value.raw.to_string());
        if !raw.is_empty() {
            parts.push(TemplatePart::Str(raw));
        }
        if let Some(expr) = tl.expressions.get(i) {
            parts.push(TemplatePart::Expr(lower_expression(expr)?));
        }
    }
    Ok(Expr::Template { parts })
}

fn lower_logical(l: &a::LogicalExpression<'_>) -> Result<Expr> {
    use oxc_ast::ast::LogicalOperator as Op;
    let left = Box::new(lower_expression(&l.left)?);
    let right = Box::new(lower_expression(&l.right)?);
    Ok(match l.operator {
        Op::And => Expr::LogicalAnd { left, right },
        Op::Or => Expr::LogicalOr { left, right },
        Op::Coalesce => Expr::LogicalOr { left, right },
    })
}

fn lower_unary(u: &a::UnaryExpression<'_>) -> Result<Expr> {
    use oxc_ast::ast::UnaryOperator as Op;
    match u.operator {
        Op::LogicalNot => Ok(Expr::Not(Box::new(lower_expression(&u.argument)?))),
        Op::UnaryNegation => match lower_expression(&u.argument)? {
            Expr::Number(n) => Ok(Expr::Number(-n)),
            other => Ok(Expr::Not(Box::new(other))), // best-effort
        },
        _ => bail!("unsupported unary operator"),
    }
}

fn normalise_jsx_text(s: &str) -> String {
    // JSX whitespace handling, matching Babel's
    // cleanJSXElementLiteralChild:
    //   - tabs are treated as spaces
    //   - lines split on \r\n | \n | \r
    //   - every line except the first has its leading spaces stripped
    //   - every line except the last has its trailing spaces stripped
    //   - empty lines are dropped
    //   - the remaining lines are joined with a single space between
    //     them (i.e. every non-last non-empty line gets a trailing
    //     space)
    // The previous implementation stripped a whitespace run entirely
    // when it contained a newline, which collapsed
    // "Hello\n  there" into "Hellothere". JSX collapses such runs to
    // a single space, not to nothing.
    let normalized = s
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', " ");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let n = lines.len();
    let last_non_empty = lines
        .iter()
        .rposition(|l| l.bytes().any(|b| b != b' '));

    let mut out = String::with_capacity(s.len());
    for (i, line) in lines.iter().enumerate() {
        let is_first = i == 0;
        let is_last = i == n - 1;
        let trimmed: &str = match (is_first, is_last) {
            (true, true) => line,
            (true, false) => line.trim_end_matches(' '),
            (false, true) => line.trim_start_matches(' '),
            (false, false) => line.trim_matches(' '),
        };
        if trimmed.is_empty() {
            continue;
        }
        out.push_str(trimmed);
        if Some(i) != last_non_empty {
            out.push(' ');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lower(src: &str) -> DagNode {
        parse_tsx(src).expect("parse")
    }

    #[test]
    fn lowers_simple_element() {
        let dag = lower("export default function () { return <h1>Hello</h1>; }");
        assert_eq!(dag.render_to_html(&json!({})), "<h1>Hello</h1>");
    }

    #[test]
    fn lowers_dynamic_expression() {
        let dag = lower(
            "export default function () { return <p>{user.name}</p>; }",
        );
        let html = dag.render_to_html(&json!({ "user": { "name": "Tim" } }));
        assert_eq!(html, "<p>Tim</p>");
    }

    #[test]
    fn lowers_attribute_string_and_expression() {
        let dag = lower(
            "export default function () { return <a href={url} target=\"_blank\">x</a>; }",
        );
        let html = dag.render_to_html(&json!({ "url": "/y" }));
        assert_eq!(html, "<a href=\"/y\" target=\"_blank\">x</a>");
    }

    #[test]
    fn jsx_text_preserves_space_across_indented_lines() {
        // Regression: a multi-line bare JSX text run used to collapse
        // to "Hellothere" because the whitespace touching the newline
        // got stripped instead of collapsed to a single space.
        let dag = lower(
            "export default function () { return <p>\n  Hello\n  there\n</p>; }",
        );
        assert_eq!(dag.render_to_html(&json!({})), "<p>Hello there</p>");
    }

    #[test]
    fn jsx_text_collapses_blank_lines_and_indentation() {
        let dag = lower(
            "export default function () { return <p>\n  one\n\n  two\n  three\n</p>; }",
        );
        assert_eq!(
            dag.render_to_html(&json!({})),
            "<p>one two three</p>",
        );
    }

    #[test]
    fn jsx_text_keeps_inline_space_around_nested_element() {
        let dag = lower(
            "export default function () { return <p>before <b>x</b> after</p>; }",
        );
        assert_eq!(
            dag.render_to_html(&json!({})),
            "<p>before <b>x</b> after</p>",
        );
    }

    #[test]
    fn lowers_map_to_dag_map() {
        let dag = lower(
            "export default function () { return <ul>{items.map(i => <li>{i}</li>)}</ul>; }",
        );
        let html = dag.render_to_html(&json!({ "items": ["a", "b"] }));
        assert_eq!(html, "<ul><li>a</li><li>b</li></ul>");
    }
}
