use super::{DEPTH, Expression, Key, Node, numeric};

const MAX_LEN: usize = 4096;
const MAX_OPS: usize = 256;

pub(super) fn parse(text: &str, remaining: &mut usize) -> Result<Expression, String> {
    if text.len() > MAX_LEN {
        return Err("expression byte limit exceeded".into());
    }
    let mut parser = Parser {
        rest: text,
        len: text.len(),
        operations: 0,
    };
    let (expr, _) = parser.expression(0, 0)?;
    parser.space();
    if !parser.rest.is_empty() {
        return parser.error("unexpected token");
    }
    *remaining = remaining
        .checked_sub(parser.operations)
        .ok_or("template operation limit exceeded")?;
    Ok(expr)
}

/// Scan up to a closing delimiter outside quotes. The parser handles
/// escape sequences and validates the contents.
pub(super) fn interpolation(
    text: &str,
    remaining: &mut usize,
) -> Result<(Expression, usize), String> {
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if i > MAX_LEN {
            break;
        }
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == delimiter {
                quote = None;
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if text[i..].starts_with("}}") {
            return Ok((parse(&text[..i], remaining)?, i + 2));
        }
    }
    Err("expected closing }} within 4096 expression bytes".into())
}

struct Parser<'a> {
    rest: &'a str,
    len: usize,
    operations: usize,
}

impl<'a> Parser<'a> {
    fn pos(&self) -> usize {
        self.len - self.rest.len()
    }

    fn space(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn eat(&mut self, token: &str) -> bool {
        self.space();
        if let Some(tail) = self.rest.strip_prefix(token) {
            self.rest = tail;
            true
        } else {
            false
        }
    }

    fn error<T>(&self, message: &str) -> Result<T, String> {
        Err(format!("expression byte {}: {message}", self.pos()))
    }

    fn operation(&mut self, depth: usize) -> Result<(), String> {
        self.operations += 1;
        if depth > DEPTH || self.operations > MAX_OPS {
            return self.error("operation or nesting limit exceeded");
        }
        Ok(())
    }

    /// Track both descent through nested parentheses and the resulting
    /// tree height. Long chains of left-associative operators grow the
    /// latter without growing the parser call stack.
    fn expression(&mut self, minimum: u8, depth: usize) -> Result<(Expression, usize), String> {
        self.operation(depth)?;
        self.space();
        let at = self.pos();
        let (mut left, mut height) = if self.eat("(") {
            let result = self.expression(0, depth + 1)?;
            if !self.eat(")") {
                return self.error("expected )");
            }
            result
        } else if self.rest.starts_with(['!', '-']) {
            let op = if self.eat("!") {
                "!"
            } else {
                self.take(1);
                "-"
            };
            let (arg, h) = self.expression(8, depth + 1)?;
            (
                Expression {
                    at,
                    node: Node::Unary(op, Box::new(arg)),
                },
                h + 1,
            )
        } else {
            let (node, h) = self.primary(depth)?;
            (Expression { at, node }, h)
        };
        loop {
            self.space();
            let at = self.pos();
            // Longer operators must match before their prefixes.
            let Some((op, prec)) = [
                ("??", 1),
                ("||", 2),
                ("&&", 3),
                ("==", 4),
                ("!=", 4),
                ("<=", 5),
                (">=", 5),
                ("<", 5),
                (">", 5),
                ("+", 6),
                ("-", 6),
                ("*", 7),
                ("/", 7),
                ("%", 7),
            ]
            .into_iter()
            .find(|(op, _)| self.rest.starts_with(op)) else {
                break;
            };
            if prec < minimum {
                break;
            }
            self.rest = &self.rest[op.len()..];
            let (right, h) = self.expression(prec + 1, depth + 1)?;
            height = height.max(h) + 1;
            self.operation(height)?;
            left = Expression {
                at,
                node: Node::Binary(op, Box::new(left), Box::new(right)),
            };
        }
        if height > DEPTH {
            return self.error("nesting limit exceeded");
        }
        Ok((left, height))
    }

    fn identifier(&mut self) -> &'a str {
        self.space();
        let count = self
            .rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        self.take(count)
    }

    fn take(&mut self, count: usize) -> &'a str {
        let (value, rest) = self.rest.split_at(count);
        self.rest = rest;
        value
    }

    fn quoted(&mut self) -> Result<String, String> {
        let quote = self.take(1);
        let mut out = String::new();
        while let Some(c) = self.rest.chars().next() {
            self.take(c.len_utf8());
            if quote.starts_with(c) {
                return Ok(out);
            }
            if c != '\\' {
                out.push(c);
                continue;
            }
            let Some(next) = self.rest.chars().next() else {
                break;
            };
            self.take(next.len_utf8());
            out.push(match next {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '\\' | '\'' | '"' => next,
                _ => return self.error("unsupported string escape"),
            });
        }
        self.error("missing closing quote")
    }

    fn digits(&mut self) -> &'a str {
        self.take(self.rest.bytes().take_while(u8::is_ascii_digit).count())
    }

    fn primary(&mut self, depth: usize) -> Result<(Node, usize), String> {
        let value = if self.rest.starts_with(['\'', '"']) {
            self.quoted()?.into()
        } else if self.rest.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            let start = self.rest;
            self.digits();
            if let Some(rest) = self.rest.strip_prefix('.') {
                self.rest = rest;
                if self.digits().is_empty() {
                    return self.error("expected fractional digits");
                }
            }
            let value = start[..start.len() - self.rest.len()]
                .parse()
                .map_err(|_| format!("expression byte {}: invalid number", self.pos()))?;
            numeric(value).map_err(|e| format!("expression byte {}: {e}", self.pos()))?
        } else {
            let name = self.identifier();
            match name {
                "true" => true.into(),
                "false" => false.into(),
                "null" => serde_json::Value::Null,
                "inputs" | "steps" | "context" | "event" => {
                    let mut path = vec![Key::Field(name.to_owned())];
                    loop {
                        let key = if self.eat(".") {
                            let key = self.identifier();
                            if key.is_empty() {
                                return self.error("expected field name");
                            }
                            Key::Field(key.to_owned())
                        } else if self.eat("[") {
                            self.space();
                            let key = if self.rest.starts_with(['\'', '"']) {
                                Key::Field(self.quoted()?)
                            } else {
                                Key::Index(self.digits().parse().map_err(|_| {
                                    format!(
                                        "expression byte {}: expected a literal key or index",
                                        self.pos()
                                    )
                                })?)
                            };
                            if !self.eat("]") {
                                return self.error("expected ]");
                            }
                            key
                        } else {
                            break;
                        };
                        self.operation(path.len())?;
                        path.push(key);
                    }
                    return Ok((Node::Path(path), 1));
                }
                _ => {
                    let Some(function) = [
                        "exists",
                        "len",
                        "trim",
                        "upper",
                        "lower",
                        "starts_with",
                        "ends_with",
                        "contains",
                    ]
                    .into_iter()
                    .find(|f| *f == name) else {
                        return self.error(
                            "expected a literal, a supported function or a scope reference",
                        );
                    };
                    if !self.eat("(") {
                        return self.error("expected (");
                    }
                    let (a, height) = self.expression(0, depth + 1)?;
                    let result = if matches!(function, "contains" | "starts_with" | "ends_with") {
                        if !self.eat(",") {
                            return self.error("expected a second argument");
                        }
                        let (b, h) = self.expression(0, depth + 1)?;
                        (
                            Node::Binary(function, Box::new(a), Box::new(b)),
                            height.max(h) + 1,
                        )
                    } else {
                        (Node::Unary(function, Box::new(a)), height + 1)
                    };
                    if !self.eat(")") {
                        return self.error("expected )");
                    }
                    return Ok(result);
                }
            }
        };
        Ok((Node::Literal(value), 1))
    }
}
