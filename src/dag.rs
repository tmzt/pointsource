//! Directed-acyclic representation of a TSX template plus the renderer.
//!
//! No JS is executed: expressions are a tiny declarative tree evaluated
//! against a `serde_json::Value` context.

use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Debug, Clone)]
pub enum DagNode {
    Element {
        tag: String,
        attrs: Vec<Attr>,
        children: Vec<DagNode>,
    },
    Component {
        name: String,
        attrs: Vec<Attr>,
        children: Vec<DagNode>,
    },
    Text(String),
    Expression(Expr),
    Map {
        source: Expr,
        item: String,
        index: Option<String>,
        body: Box<DagNode>,
    },
    Fragment(Vec<DagNode>),
}

#[derive(Debug, Clone)]
pub enum Attr {
    Static { name: String, value: String },
    Dynamic { name: String, value: Expr },
    Spread(Expr),
}

#[derive(Debug, Clone)]
pub enum Expr {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Ident(String),
    Member { object: Box<Expr>, property: String },
    Index { object: Box<Expr>, index: Box<Expr> },
    Template { parts: Vec<TemplatePart> },
    Conditional { test: Box<Expr>, consequent: Box<Expr>, alternate: Box<Expr> },
    LogicalAnd { left: Box<Expr>, right: Box<Expr> },
    LogicalOr { left: Box<Expr>, right: Box<Expr> },
    Not(Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum TemplatePart {
    Str(String),
    Expr(Expr),
}

#[derive(Default)]
struct Scope<'a> {
    parent: Option<&'a Scope<'a>>,
    bindings: HashMap<String, Value>,
}

impl<'a> Scope<'a> {
    fn new() -> Self {
        Self::default()
    }
    fn child(&'a self) -> Scope<'a> {
        Scope { parent: Some(self), bindings: HashMap::new() }
    }
    fn bind(&mut self, name: impl Into<String>, value: Value) {
        self.bindings.insert(name.into(), value);
    }
    fn lookup(&self, name: &str) -> Option<&Value> {
        if let Some(v) = self.bindings.get(name) {
            return Some(v);
        }
        self.parent.and_then(|p| p.lookup(name))
    }
}

impl Expr {
    fn eval(&self, ctx: &Value, scope: &Scope) -> Value {
        match self {
            Expr::Null => Value::Null,
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Number(n) => serde_json::Number::from_f64(*n)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Expr::String(s) => Value::String(s.clone()),
            Expr::Ident(name) => {
                if let Some(v) = scope.lookup(name) {
                    return v.clone();
                }
                ctx.get(name).cloned().unwrap_or(Value::Null)
            }
            Expr::Member { object, property } => {
                let obj = object.eval(ctx, scope);
                obj.get(property).cloned().unwrap_or(Value::Null)
            }
            Expr::Index { object, index } => {
                let obj = object.eval(ctx, scope);
                let idx = index.eval(ctx, scope);
                match idx {
                    Value::Number(n) => n
                        .as_u64()
                        .and_then(|i| obj.get(i as usize).cloned())
                        .unwrap_or(Value::Null),
                    Value::String(k) => obj.get(&k).cloned().unwrap_or(Value::Null),
                    _ => Value::Null,
                }
            }
            Expr::Template { parts } => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        TemplatePart::Str(s) => out.push_str(s),
                        TemplatePart::Expr(e) => out.push_str(&stringify(&e.eval(ctx, scope))),
                    }
                }
                Value::String(out)
            }
            Expr::Conditional { test, consequent, alternate } => {
                if truthy(&test.eval(ctx, scope)) {
                    consequent.eval(ctx, scope)
                } else {
                    alternate.eval(ctx, scope)
                }
            }
            Expr::LogicalAnd { left, right } => {
                let l = left.eval(ctx, scope);
                if !truthy(&l) {
                    l
                } else {
                    right.eval(ctx, scope)
                }
            }
            Expr::LogicalOr { left, right } => {
                let l = left.eval(ctx, scope);
                if truthy(&l) {
                    l
                } else {
                    right.eval(ctx, scope)
                }
            }
            Expr::Not(e) => Value::Bool(!truthy(&e.eval(ctx, scope))),
        }
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn stringify(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl DagNode {
    pub fn render_to_html(&self, ctx: &Value) -> String {
        let scope = Scope::new();
        let mut out = String::new();
        self.write_html(&mut out, ctx, &scope);
        out
    }

    fn write_html(&self, out: &mut String, ctx: &Value, scope: &Scope) {
        match self {
            DagNode::Text(s) => escape_html_into(out, s),
            DagNode::Expression(e) => escape_html_into(out, &stringify(&e.eval(ctx, scope))),
            DagNode::Fragment(children) => {
                for c in children {
                    c.write_html(out, ctx, scope);
                }
            }
            DagNode::Element { tag, attrs, children } => {
                let _ = write!(out, "<{tag}");
                write_attrs(out, attrs, ctx, scope);
                if is_void_element(tag) && children.is_empty() {
                    out.push_str(" />");
                    return;
                }
                out.push('>');
                for c in children {
                    c.write_html(out, ctx, scope);
                }
                let _ = write!(out, "</{tag}>");
            }
            DagNode::Component { name, .. } => {
                // Components are looked up at lowering / build time; an
                // unresolved component renders as an HTML comment so the
                // page is still inspectable.
                let _ = write!(out, "<!-- unresolved component: {name} -->");
            }
            DagNode::Map { source, item, index, body } => {
                let arr = source.eval(ctx, scope);
                if let Value::Array(items) = arr {
                    for (i, v) in items.into_iter().enumerate() {
                        let mut child = scope.child();
                        child.bind(item.clone(), v);
                        if let Some(idx_name) = index {
                            child.bind(idx_name.clone(), Value::Number((i as u64).into()));
                        }
                        body.write_html(out, ctx, &child);
                    }
                }
            }
        }
    }
}

fn write_attrs(out: &mut String, attrs: &[Attr], ctx: &Value, scope: &Scope) {
    for attr in attrs {
        match attr {
            Attr::Static { name, value } => {
                let _ = write!(out, " {name}=\"");
                escape_attr_into(out, value);
                out.push('"');
            }
            Attr::Dynamic { name, value } => {
                let v = value.eval(ctx, scope);
                if matches!(v, Value::Null | Value::Bool(false)) {
                    continue;
                }
                if let Value::Bool(true) = v {
                    let _ = write!(out, " {name}");
                    continue;
                }
                let s = stringify(&v);
                let _ = write!(out, " {name}=\"");
                escape_attr_into(out, &s);
                out.push('"');
            }
            Attr::Spread(expr) => {
                if let Value::Object(map) = expr.eval(ctx, scope) {
                    for (k, v) in map {
                        if matches!(v, Value::Null | Value::Bool(false)) {
                            continue;
                        }
                        if let Value::Bool(true) = v {
                            let _ = write!(out, " {k}");
                            continue;
                        }
                        let s = stringify(&v);
                        let _ = write!(out, " {k}=\"");
                        escape_attr_into(out, &s);
                        out.push('"');
                    }
                }
            }
        }
    }
}

fn escape_html_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            _ => out.push(c),
        }
    }
}

fn escape_attr_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "source"
            | "track"
            | "wbr"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_simple_element_with_text() {
        let dag = DagNode::Element {
            tag: "h1".into(),
            attrs: vec![],
            children: vec![DagNode::Text("Hello".into())],
        };
        assert_eq!(dag.render_to_html(&Value::Null), "<h1>Hello</h1>");
    }

    #[test]
    fn renders_expression_against_context() {
        let dag = DagNode::Element {
            tag: "p".into(),
            attrs: vec![],
            children: vec![DagNode::Expression(Expr::Member {
                object: Box::new(Expr::Ident("user".into())),
                property: "name".into(),
            })],
        };
        let ctx = json!({ "user": { "name": "Ada <3" } });
        assert_eq!(dag.render_to_html(&ctx), "<p>Ada &lt;3</p>");
    }

    #[test]
    fn renders_map_with_item_binding() {
        let dag = DagNode::Element {
            tag: "ul".into(),
            attrs: vec![],
            children: vec![DagNode::Map {
                source: Expr::Ident("items".into()),
                item: "it".into(),
                index: None,
                body: Box::new(DagNode::Element {
                    tag: "li".into(),
                    attrs: vec![],
                    children: vec![DagNode::Expression(Expr::Ident("it".into()))],
                }),
            }],
        };
        let ctx = json!({ "items": ["a", "b", "c"] });
        assert_eq!(dag.render_to_html(&ctx), "<ul><li>a</li><li>b</li><li>c</li></ul>");
    }

    #[test]
    fn renders_dynamic_attribute() {
        let dag = DagNode::Element {
            tag: "a".into(),
            attrs: vec![Attr::Dynamic {
                name: "href".into(),
                value: Expr::Ident("url".into()),
            }],
            children: vec![DagNode::Text("link".into())],
        };
        let ctx = json!({ "url": "/x?y=1" });
        assert_eq!(dag.render_to_html(&ctx), "<a href=\"/x?y=1\">link</a>");
    }

    #[test]
    fn void_element_without_children_self_closes() {
        let dag = DagNode::Element {
            tag: "br".into(),
            attrs: vec![],
            children: vec![],
        };
        assert_eq!(dag.render_to_html(&Value::Null), "<br />");
    }
}
