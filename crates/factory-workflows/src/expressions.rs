//! Pure expressions shared by the editor, guards, actions, inputs and outputs.
//!
//! A guard's `bruk.when.params.expr` contains one expression. In a value,
//! `{{ expr }}` alone preserves the JSON type. Surround it with other text
//! to interpolate as text (objects and arrays become compact JSON). Object
//! keys and results of evaluation are never templates.
//!
//! - Roots: `inputs`, `steps`, `context`, `event`. Select by `.name`, a
//!   quoted key such as `["build-step"]`, or a nonnegative array index.
//! - Literals: decimal numbers, booleans, null, single or double quoted
//!   text. Backslash escapes quotes, backslash, n, r and t.
//! - Precedence, highest first: parentheses, calls and selectors, unary
//!   `! -`, then `* / %`, `+ -`, `< <= > >=`, `== !=`, `&&`, `||`, `??`.
//!   Binary operators associate left. The last three short-circuit.
//!   Numbers have the runtime's safe integer range. Plus concatenates
//!   two strings. Logical operands must be booleans. No coercion.
//! - `exists(x)` distinguishes missing from explicit null. A missing
//!   value is an error except under `exists` or on the left of `??`,
//!   which defaults both null and missing. Text functions are `trim`,
//!   `lower`, `upper`, `contains`, `starts_with`, `ends_with`. `len` counts
//!   Unicode scalar values in a string or items in an array.
//! - At most 4096 UTF-8 bytes and 256 operations per expression, 32
//!   levels of nesting. One template has 4096 operations across fields.
//!   Each parse and evaluation has a 1 MiB data budget for copied strings
//!   and keys plus 16 bytes per JSON value. No user functions, loops,
//!   dynamic references or host calls.

mod parser;
mod rename;
#[cfg(test)]
mod tests;

use factory_module_api::steps::StepValueType as Type;
use serde_json::Value;

use crate::chart::child;

const DEPTH: usize = 32;
const BYTES: usize = 1 << 20;
const OPERATIONS: usize = 4096;

/// Limits cover copying a structured output as well as computing one.
/// Check before cloning it, including values coming from other providers.
struct Budget(usize);

impl Budget {
    fn charge(&mut self, amount: usize) -> Result<(), String> {
        self.0 = self
            .0
            .checked_sub(amount)
            .ok_or("expression data limit exceeded")?;
        Ok(())
    }

    fn value(&mut self, value: &Value, depth: usize) -> Result<(), String> {
        if depth > DEPTH {
            return Err("expression data nesting limit exceeded".into());
        }
        self.charge(16)?;
        match value {
            Value::Array(items) => {
                for item in items {
                    self.value(item, depth + 1)?;
                }
            }
            Value::Object(fields) => {
                for (key, value) in fields {
                    self.charge(key.len())?;
                    self.value(value, depth + 1)?;
                }
            }
            Value::String(text) => self.charge(text.len())?,
            _ => {}
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expression {
    at: usize,
    node: Node,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Literal(Value),
    Path(Vec<Key>),
    Unary(&'static str, Box<Expression>),
    Binary(&'static str, Box<Expression>, Box<Expression>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Field(String),
    Index(usize),
}

impl Expression {
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut remaining = OPERATIONS;
        parser::parse(source, &mut remaining)
    }

    /// Recognize exactly a comparison of a result field with a literal.
    /// Keep compound conditions, partial matches and computed values opaque.
    pub(crate) fn result_equality(&self, invoke: &str) -> Option<(&str, &Value)> {
        self.comparison(invoke, false)
    }

    fn comparison(&self, invoke: &str, recorded: bool) -> Option<(&str, &Value)> {
        let Node::Binary("==", a, b) = &self.node else {
            return None;
        };
        // A null fallback cannot have applied to a known numeric exit.
        fn operand(e: &Expression, recorded: bool) -> &Node {
            match &e.node {
                Node::Binary("??", left, _) if recorded => &left.node,
                node => node,
            }
        }
        let (path, value) = match (operand(a, recorded), operand(b, recorded)) {
            (Node::Path(p), Node::Literal(v)) | (Node::Literal(v), Node::Path(p)) => (p, v),
            _ => return None,
        };
        let [Key::Field(root), Key::Field(id), Key::Field(field)] = path.as_slice() else {
            return None;
        };
        ((root == "event" && id == "output") || (root == "steps" && id == invoke))
            .then_some((field, value))
    }

    /// Only disjunctions of exact comparisons with this shell result.
    pub(crate) fn exit_codes(&self, invoke: &str) -> Option<Vec<i64>> {
        if let Node::Binary("||", left, right) = &self.node {
            let mut codes = left.exit_codes(invoke)?;
            codes.extend(right.exit_codes(invoke)?);
            return Some(codes);
        }
        let ("exit_code", value) = self.result_equality(invoke)? else {
            return None;
        };
        Some(vec![value.as_i64()?])
    }

    /// For a recorded exit only. A selected conjunction establishes
    /// both halves. An alternative must constrain the exit on each arm.
    /// Future route labels still require an exact, standalone guard.
    pub(crate) fn recorded_exits(&self, invoke: &str, taken: bool) -> Option<Vec<i64>> {
        match &self.node {
            Node::Binary("&&", a, b) if taken => a
                .recorded_exits(invoke, true)
                .or_else(|| b.recorded_exits(invoke, true)),
            Node::Binary("||", a, b) => {
                let mut codes = a.recorded_exits(invoke, taken)?;
                codes.extend(b.recorded_exits(invoke, taken)?);
                Some(codes)
            }
            _ => {
                let ("exit_code", value) = self.comparison(invoke, true)? else {
                    return None;
                };
                Some(vec![value.as_i64()?])
            }
        }
    }

    pub fn references(&self) -> Vec<Vec<String>> {
        let mut refs = Vec::new();
        self.collect(&mut refs);
        refs
    }

    /// An artifact source is exactly one literal selector. A transformation,
    /// fallback or data supplied by the workflow cannot stand in for the ID.
    pub(crate) fn artifact_source(&self) -> Option<(String, String)> {
        let Node::Path(path) = &self.node else {
            return None;
        };
        let [
            Key::Field(root),
            Key::Field(step),
            Key::Field(field),
            Key::Field(name),
        ] = path.as_slice()
        else {
            return None;
        };
        (root == "steps" && field == "artifacts").then(|| (step.clone(), name.clone()))
    }

    pub(crate) fn artifact_input(&self) -> Option<String> {
        let Node::Path(path) = &self.node else {
            return None;
        };
        let [Key::Field(root), Key::Field(group), Key::Field(name)] = path.as_slice() else {
            return None;
        };
        (root == "inputs" && group == "artifacts").then(|| name.clone())
    }

    fn collect(&self, refs: &mut Vec<Vec<String>>) {
        match &self.node {
            Node::Path(path) => refs.push(
                path.iter()
                    .map(|key| match key {
                        Key::Field(field) => field.clone(),
                        Key::Index(i) => i.to_string(),
                    })
                    .collect(),
            ),
            Node::Unary(_, arg) => arg.collect(refs),
            Node::Binary(_, left, right) => {
                left.collect(refs);
                right.collect(refs);
            }
            Node::Literal(_) => {}
        }
    }

    pub fn evaluate(&self, scope: &Value) -> Result<Value, String> {
        self.required(scope, &mut Budget(BYTES))
    }

    /// Infer a guard from a partial scope. Missing fields are unknown, even
    /// inside exists() or ??, because the run may still supply them.
    pub(crate) fn known_boolean(&self, scope: &Value) -> Option<bool> {
        match &self.node {
            Node::Unary("!", arg) => arg.known_boolean(scope).map(|v| !v),
            Node::Binary(op @ ("&&" | "||"), left, right) => {
                // Either side can rule out a conjunction or establish a disjunction.
                let decisive = *op == "||";
                match left.known_boolean(scope) {
                    Some(value) if value == decisive => Some(value),
                    Some(_) => right.known_boolean(scope),
                    None => right.known_boolean(scope).filter(|&v| v == decisive),
                }
            }
            _ => {
                for path in self.references() {
                    path.iter().try_fold(scope, |v, key| v.get(key))?;
                }
                self.evaluate(scope).ok()?.as_bool()
            }
        }
    }

    pub(crate) fn evaluate_optional(&self, scope: &Value) -> Result<Option<Value>, String> {
        self.eval(scope, &mut Budget(BYTES))
    }

    /// Check both sides of even short-circuiting operations before showing
    /// a synthetic preview. Only scalar sources are available to bindings.
    /// Numbers still need range and integrality checks at observation time.
    pub(crate) fn binding_type(
        &self,
        source: &mut impl FnMut(&[String]) -> Result<Type, &'static str>,
    ) -> Result<Option<Type>, &'static str> {
        use Type::{Bool, Number, Text};
        const INVALID: &str = "incompatible types in event expression";
        Ok(match &self.node {
            Node::Literal(Value::Bool(_)) => Some(Bool),
            Node::Literal(Value::Number(_)) => Some(Number),
            Node::Literal(Value::String(_)) => Some(Text),
            Node::Literal(Value::Null) => None,
            Node::Literal(_) => return Err(INVALID),
            Node::Path(keys) => {
                let path = keys
                    .iter()
                    .map(|key| match key {
                        Key::Field(name) => Ok(name.clone()),
                        Key::Index(_) => Err("expected named fields in an event selector"),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Some(match source(&path)? {
                    Type::Integer => Number,
                    other => other,
                })
            }
            Node::Unary(op, arg) => match (*op, arg.binding_type(source)?) {
                ("exists", _) | ("!", Some(Bool)) => Some(Bool),
                ("-", Some(Number)) | ("len", Some(Text)) => Some(Number),
                ("trim" | "upper" | "lower", Some(Text)) => Some(Text),
                _ => return Err(INVALID),
            },
            Node::Binary(op, left, right) => {
                match (*op, left.binding_type(source)?, right.binding_type(source)?) {
                    ("??", a, b) if a.is_none() || b.is_none() || a == b => a.or(b),
                    ("==" | "!=", _, _)
                    | ("&&" | "||", Some(Bool), Some(Bool))
                    | ("starts_with" | "ends_with" | "contains", Some(Text), Some(Text))
                    | ("<" | "<=" | ">" | ">=", Some(Number), Some(Number)) => Some(Bool),
                    ("+", Some(Text), Some(Text)) => Some(Text),
                    ("+" | "-" | "*" | "/" | "%", Some(Number), Some(Number)) => Some(Number),
                    _ => return Err(INVALID),
                }
            }
        })
    }

    /// Observation fields accept a scalar literal or a single typed
    /// expression. Interpolating into free-form text is never allowed.
    pub(crate) fn binding(value: &Value) -> Result<Self, &'static str> {
        let template = Template::parse(value).map_err(|_| "invalid event expression")?;
        if template.is_literal() && !value.is_array() && !value.is_object() {
            return Ok(Self {
                at: 0,
                node: Node::Literal(value.clone()),
            });
        }
        if let [(pointer, parts)] = template.fields.as_slice()
            && pointer.is_empty()
            && let [Part::Expression(_, expression)] = parts.as_slice()
        {
            return Ok(expression.clone());
        }
        Err("expected a scalar or one {{ expression }}")
    }

    fn required(&self, scope: &Value, budget: &mut Budget) -> Result<Value, String> {
        self.eval(scope, budget)?.ok_or_else(|| {
            format!(
                "expression byte {}: missing value, use ?? for a default",
                self.at
            )
        })
    }

    fn eval(&self, scope: &Value, budget: &mut Budget) -> Result<Option<Value>, String> {
        self.compute(scope, budget).map_err(|message| {
            if message.starts_with("expression byte ") {
                message
            } else {
                format!("expression byte {}: {message}", self.at)
            }
        })
    }

    fn compute(&self, scope: &Value, budget: &mut Budget) -> Result<Option<Value>, String> {
        let value = match &self.node {
            Node::Literal(v) => v.clone(),
            Node::Path(path) => {
                let mut current = scope;
                for key in path {
                    let next = match (current, key) {
                        (Value::Object(m), Key::Field(key)) => m.get(key),
                        (Value::Array(a), Key::Index(i)) => a.get(*i),
                        (Value::Null, _) => None,
                        _ => return Err("expected an object property or an array index".into()),
                    };
                    let Some(next) = next else { return Ok(None) };
                    current = next;
                }
                budget.value(current, 0)?;
                return Ok(Some(current.clone()));
            }
            Node::Unary("exists", arg) => Value::Bool(arg.eval(scope, budget)?.is_some()),
            Node::Unary(op, arg) => {
                let arg = arg.required(scope, budget)?;
                match *op {
                    "!" => Value::Bool(!boolean(&arg)?),
                    "-" => numeric(-number(&arg)?)?,
                    "trim" => text(&arg)?.trim().into(),
                    "upper" => text(&arg)?.to_uppercase().into(),
                    "lower" => text(&arg)?.to_lowercase().into(),
                    "len" => match arg {
                        Value::Array(a) => a.len().into(),
                        _ => text(&arg)?.chars().count().into(),
                    },
                    _ => unreachable!(),
                }
            }
            Node::Binary("??", a, b) => {
                if let Some(v) = a.eval(scope, budget)?.filter(|v| !v.is_null()) {
                    return Ok(Some(v));
                }
                return b.eval(scope, budget);
            }
            Node::Binary(op, a, b) => {
                let left = a.required(scope, budget)?;
                if *op == "&&" && !boolean(&left)? || *op == "||" && boolean(&left)? {
                    return Ok(Some(left));
                }
                let right = b.required(scope, budget)?;
                binary(op, left, right)?
            }
        };
        budget.value(&value, 0)?;
        Ok(Some(value))
    }
}

fn text(value: &Value) -> Result<&str, String> {
    value.as_str().ok_or_else(|| "expected text".into())
}

fn boolean(value: &Value) -> Result<bool, String> {
    value.as_bool().ok_or_else(|| "expected a boolean".into())
}

fn number(value: &Value) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|n| n.abs() <= 9_007_199_254_740_991.)
        .ok_or_else(|| "expected a number in the safe range".into())
}

fn numeric(n: f64) -> Result<Value, String> {
    if !n.is_finite() || n.abs() > 9_007_199_254_740_991. {
        return Err("numeric result out of range".into());
    }
    Ok(if n.fract() == 0. {
        (n as i64).into()
    } else {
        n.into()
    })
}

fn binary(op: &str, a: Value, b: Value) -> Result<Value, String> {
    Ok(match op {
        "&&" | "||" => boolean(&b)?.into(),
        "==" | "!=" => {
            let equal = if a.is_number() && b.is_number() {
                number(&a)? == number(&b)?
            } else {
                a == b
            };
            (equal == (op == "==")).into()
        }
        "starts_with" => text(&a)?.starts_with(text(&b)?).into(),
        "ends_with" => text(&a)?.ends_with(text(&b)?).into(),
        "contains" => text(&a)?.contains(text(&b)?).into(),
        "+" if a.is_string() => format!("{}{}", text(&a)?, text(&b)?).into(),
        _ => {
            let (x, y) = (number(&a)?, number(&b)?);
            match op {
                "<" => (x < y).into(),
                "<=" => (x <= y).into(),
                ">" => (x > y).into(),
                ">=" => (x >= y).into(),
                "+" => numeric(x + y)?,
                "-" => numeric(x - y)?,
                "*" => numeric(x * y)?,
                "/" | "%" if y == 0. => return Err("division by zero".into()),
                "/" => numeric(x / y)?,
                "%" => numeric(x % y)?,
                _ => unreachable!(),
            }
        }
    })
}

/// Original JSON plus parsed interpolations. A pointer always identifies
/// a string leaf in the authored JSON, never data supplied by another job.
#[derive(Clone, Debug)]
pub struct Template {
    original: Value,
    fields: Vec<(String, Vec<Part>)>,
}

#[derive(Clone, Debug)]
enum Part {
    Text(String),
    Expression(usize, Expression),
}

impl Template {
    pub fn parse(value: &Value) -> Result<Self, String> {
        Budget(BYTES).value(value, 0)?;
        let mut fields = Vec::new();
        let mut remaining = OPERATIONS;
        scan(value, "", &mut fields, &mut remaining, &mut Budget(BYTES))?;
        Ok(Self {
            original: value.clone(),
            fields,
        })
    }

    /// The source pointer and path for each read, with the last flag set only
    /// when the expression passes that value through without a conversion.
    pub(crate) fn bindings(&self) -> Vec<(&str, Vec<String>, bool)> {
        let mut reads = Vec::new();
        for (pointer, parts) in &self.fields {
            for part in parts {
                if let Part::Expression(_, expr) = part {
                    let direct = parts.len() == 1 && matches!(expr.node, Node::Path(_));
                    reads.extend(
                        expr.references()
                            .into_iter()
                            .map(|path| (pointer.as_str(), path, direct)),
                    );
                }
            }
        }
        reads
    }

    pub fn is_literal(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn references(&self) -> Vec<Vec<String>> {
        let mut refs = Vec::new();
        for (_, parts) in &self.fields {
            for part in parts {
                if let Part::Expression(_, expr) = part {
                    expr.collect(&mut refs);
                }
            }
        }
        refs
    }

    pub fn evaluate(&self, scope: &Value) -> Result<Value, String> {
        let mut budget = Budget(BYTES);
        budget.value(&self.original, 0)?;
        let mut output = self.original.clone();
        for (pointer, parts) in &self.fields {
            let field = output.pointer_mut(pointer).expect("parsed template string");
            let mut rendered = String::new();
            for part in parts {
                match part {
                    Part::Text(text) => rendered.push_str(text),
                    Part::Expression(offset, expr) => {
                        let value = expr
                            .required(scope, &mut budget)
                            .map_err(|e| at_field(pointer, *offset, e))?;
                        if parts.len() == 1 {
                            *field = value;
                            break;
                        }
                        match value {
                            Value::String(text) => rendered.push_str(&text),
                            _ => rendered.push_str(&value.to_string()),
                        }
                        if rendered.len() > BYTES {
                            return Err(format!("{pointer}: rendered text limit exceeded"));
                        }
                    }
                }
            }
            if parts.len() > 1 {
                *field = Value::String(rendered);
            }
        }
        Budget(BYTES).value(&output, 0)?;
        Ok(output)
    }
}

fn scan(
    value: &Value,
    pointer: &str,
    fields: &mut Vec<(String, Vec<Part>)>,
    remaining: &mut usize,
    pointers: &mut Budget,
) -> Result<(), String> {
    // A large map key can be a shared prefix of many interpolated fields.
    pointers.charge(pointer.len())?;
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan(
                    item,
                    &child(pointer, &i.to_string()),
                    fields,
                    remaining,
                    pointers,
                )?;
            }
        }
        Value::Object(map) => {
            for (key, value) in map {
                scan(value, &child(pointer, key), fields, remaining, pointers)?;
            }
        }
        Value::String(text) if text.contains("{{") => {
            let mut parts = vec![];
            let mut pos = 0;
            while let Some(index) = text[pos..].find("{{") {
                if index != 0 {
                    parts.push(Part::Text(text[pos..pos + index].to_owned()));
                }
                pos += index + 2;
                let (expr, consumed) = parser::interpolation(&text[pos..], remaining)
                    .map_err(|e| at_field(pointer, pos, e))?;
                parts.push(Part::Expression(pos, expr));
                pos += consumed;
            }
            if pos < text.len() {
                parts.push(Part::Text(text[pos..].to_owned()));
            }
            fields.push((pointer.into(), parts));
        }
        _ => {}
    }
    Ok(())
}

fn at_field(pointer: &str, offset: usize, message: String) -> String {
    if pointer.is_empty() {
        format!("at byte {offset}: {message}")
    } else {
        format!("{pointer}: at byte {offset}: {message}")
    }
}
