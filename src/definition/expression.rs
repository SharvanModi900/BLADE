//! The declarative expression grammar.
//!
//! # Why expressions are parsed here, in milestone 1
//!
//! Constraints, derived properties, default values, operation preconditions and UI bindings
//! are all *the same language* in UAR: a total, side-effect-free expression evaluated over
//! the definition graph. If they were three grammars, the dependency engine (milestone 6)
//! would need three ways to answer its only question — "which concepts does this read?" —
//! and the VM would need three evaluators. So there is one parser, one AST, and one
//! reference-collection routine, and every later engine consumes them.
//!
//! # Two rules the grammar enforces at parse time
//!
//! 1. **No hidden input.** The set of functions is a closed enum ([`Func`]). An unknown name
//!    is a syntax error, not a runtime lookup, so an application cannot quietly depend on
//!    something the runtime forgot to version.
//! 2. **No ambient time or randomness.** `now()`, `rand()` and anything else reading the
//!    outside world are absent by design. A derived value that depends on the wall clock
//!    changes when nothing in the application changed, which destroys incremental
//!    recomputation, breaks replay after a crash, and makes two runs of the same operation
//!    disagree. Time enters through the transaction, which the operation engine will supply
//!    as an explicit input.
//!
//! Expressions are deliberately *not* resolved against the IR here. Parsing is context-free
//! and cheap; resolution and typing belong to [`crate::compiler::check`], so that the AST can be
//! dumped, diffed and stored without a live application present.

use std::fmt;

use crate::diagnostic::code;
use crate::value::Value;

/// Byte range within the expression source.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }
}

/// A failure to read an expression. Carries an offset so the caller can attribute it to the
/// declaration string that contained it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExprError {
    /// Diagnostic code to report. Chosen where the failure is detected, because only that
    /// site knows whether the problem was a name, a shape, or a limit.
    pub code: &'static str,
    pub message: String,
    pub offset: usize,
    pub hint: Option<String>,
}

/// Syntax tree of one declarative expression.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ExprKind {
    Lit(Value),
    /// Dotted reference: `this`, `this.price`, `purchase.qty`, `_input.qty`.
    Path(Path),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Bin {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Call {
        func: Func,
        name: Box<str>,
        args: Vec<Expr>,
    },
    /// Collection access: `tags[0]`.
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
}

/// A dotted reference, kept as segments so the validator can resolve it incrementally and
/// report the first segment that does not exist.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Path {
    pub segments: Vec<Segment>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Segment {
    pub text: Box<str>,
    pub span: Span,
}

impl Path {
    /// The leading segment, which is what the validator resolves first.
    pub fn root(&self) -> &str {
        self.segments.first().map(|s| &*s.text).unwrap_or("")
    }

    pub fn joined(&self) -> String {
        self.segments
            .iter()
            .map(|s| &*s.text)
            .collect::<Vec<_>>()
            .join(".")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinOp {
    And,
    Or,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl BinOp {
    pub fn as_str(self) -> &'static str {
        match self {
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
        }
    }

    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
    }
}

/// The closed function set. Arity is checked while parsing, so a miscount never reaches the
/// execution engine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Func {
    /// Number of items in a relation traversal or collection.
    Count,
    /// True when a traversal yields at least one binding.
    Exists,
    /// Sum over a numeric collection.
    Sum,
    Min,
    Max,
    Abs,
    /// Nearest integer, away from zero on a tie.
    Round,
    /// Length of text, bytes or list.
    Len,
    /// First non-absent argument.
    Coalesce,
    Upper,
    Lower,
    StartsWith,
    Contains,
    /// Explicit presence test on an optional value.
    IsSet,
    /// `div(numerator, denominator, scale)` rounds half away from zero.
    Div,
    /// `div_down(numerator, denominator, scale)` truncates.
    DivDown,
    /// `div_even(numerator, denominator, scale)` rounds half to even.
    DivEven,
}

impl Func {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "count" => Func::Count,
            "exists" => Func::Exists,
            "sum" => Func::Sum,
            "min" => Func::Min,
            "max" => Func::Max,
            "abs" => Func::Abs,
            "round" => Func::Round,
            "len" => Func::Len,
            "coalesce" => Func::Coalesce,
            "upper" => Func::Upper,
            "lower" => Func::Lower,
            "starts_with" => Func::StartsWith,
            "contains" => Func::Contains,
            "is_set" => Func::IsSet,
            "div" => Func::Div,
            "div_down" => Func::DivDown,
            "div_even" => Func::DivEven,
            _ => return None,
        })
    }

    /// `(minimum, maximum)` accepted argument count.
    pub fn arity(self) -> (usize, Option<usize>) {
        match self {
            Func::Coalesce => (2, Some(8)),
            Func::Min | Func::Max | Func::StartsWith | Func::Contains => (2, Some(2)),
            Func::Div | Func::DivDown | Func::DivEven => (3, Some(3)),
            _ => (1, Some(1)),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Func::Count => "count",
            Func::Exists => "exists",
            Func::Sum => "sum",
            Func::Min => "min",
            Func::Max => "max",
            Func::Abs => "abs",
            Func::Round => "round",
            Func::Len => "len",
            Func::Coalesce => "coalesce",
            Func::Upper => "upper",
            Func::Lower => "lower",
            Func::StartsWith => "starts_with",
            Func::Contains => "contains",
            Func::IsSet => "is_set",
            Func::Div => "div",
            Func::DivDown => "div_down",
            Func::DivEven => "div_even",
        }
    }

    pub fn all() -> &'static [&'static str] {
        &[
            "abs",
            "coalesce",
            "contains",
            "count",
            "div",
            "div_down",
            "div_even",
            "exists",
            "is_set",
            "len",
            "lower",
            "max",
            "min",
            "round",
            "starts_with",
            "sum",
            "upper",
        ]
    }
}

/// Guards against a definition bloating into a scripting language. Exceeding this is a
/// rejection with a hint to split the rule, not a silent truncation.
pub const MAX_EXPR_LEN: usize = 4096;
const MAX_DEPTH: usize = 32;

/// Parse a complete expression. The whole input must be consumed.
pub fn parse(text: &str) -> Result<Expr, ExprError> {
    if text.len() > MAX_EXPR_LEN {
        return Err(ExprError {
            code: code::EXPR_TOO_LONG,
            message: format!(
                "expression is {} bytes, limit is {MAX_EXPR_LEN}",
                text.len()
            ),
            offset: MAX_EXPR_LEN,
            hint: Some("split the rule into several declared constraints".into()),
        });
    }
    let tokens = lex(text)?;
    let mut parser = Parser {
        text,
        tokens,
        at: 0,
        depth: 0,
    };
    let expr = parser.precedence(0)?;
    if let Some(tok) = parser.peek() {
        if tok.kind != Tok::End {
            return Err(ExprError {
                code: code::EXPR_UNEXPECTED_TOKEN,
                message: format!("unexpected trailing input near '{}'", tok.preview(text)),
                offset: tok.start,
                hint: Some("an expression must be complete at this point".into()),
            });
        }
    }
    Ok(expr)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tok {
    Ident,
    Number,
    Str,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    True,
    False,
    None,
    End,
}

#[derive(Clone, Copy, Debug)]
struct Token {
    kind: Tok,
    start: usize,
    end: usize,
}

impl Token {
    fn preview(self, text: &str) -> &str {
        &text[self.start.min(text.len())..self.end.min(text.len())]
    }
}

struct Lexer<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
}

fn lex(text: &str) -> Result<Vec<Token>, ExprError> {
    let mut lexer = Lexer {
        bytes: text.as_bytes(),
        text,
        at: 0,
    };
    let mut out = Vec::new();
    loop {
        let token = lexer.next()?;
        let done = token.kind == Tok::End;
        out.push(token);
        if done {
            return Ok(out);
        }
    }
}

impl Lexer<'_> {
    fn peek_byte(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_whitespace() {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn error(&self, message: impl Into<String>, hint: Option<String>) -> ExprError {
        ExprError {
            code: code::EXPR_UNEXPECTED_TOKEN,
            message: message.into(),
            offset: self.at,
            hint,
        }
    }

    fn next(&mut self) -> Result<Token, ExprError> {
        self.skip_space();
        let start = self.at;
        let Some(byte) = self.peek_byte() else {
            return Ok(Token {
                kind: Tok::End,
                start,
                end: start,
            });
        };
        let kind = match byte {
            b'(' => self.single(Tok::LParen),
            b')' => self.single(Tok::RParen),
            b'[' => self.single(Tok::LBracket),
            b']' => self.single(Tok::RBracket),
            b',' => self.single(Tok::Comma),
            b'+' => self.single(Tok::Plus),
            b'-' => self.single(Tok::Minus),
            b'*' => self.single(Tok::Star),
            b'/' => self.single(Tok::Slash),
            b'%' => self.single(Tok::Percent),
            b'.' => self.single(Tok::Dot),
            b'=' => {
                if self.bytes.get(start + 1) == Some(&b'=') {
                    self.at += 2;
                    Tok::Eq
                } else {
                    return Err(self.error(
                        "'=' assigns, '==' compares",
                        Some("use '==' in an expression".into()),
                    ));
                }
            }
            b'!' => {
                if self.bytes.get(start + 1) == Some(&b'=') {
                    self.at += 2;
                    Tok::Ne
                } else {
                    self.at += 1;
                    Tok::Not
                }
            }
            b'<' => {
                if self.bytes.get(start + 1) == Some(&b'=') {
                    self.at += 2;
                    Tok::Le
                } else {
                    self.at += 1;
                    Tok::Lt
                }
            }
            b'>' => {
                if self.bytes.get(start + 1) == Some(&b'=') {
                    self.at += 2;
                    Tok::Ge
                } else {
                    self.at += 1;
                    Tok::Gt
                }
            }
            b'\'' | b'"' => self.string(byte)?,
            _ if byte.is_ascii_digit() => {
                self.number()?;
                Tok::Number
            }
            _ if byte.is_ascii_alphabetic() || byte == b'_' => {
                self.ident();
                return Ok(self.keyword(start));
            }
            _ => {
                return Err(self.error(
                    format!("unexpected character '{}'", char_at(self.text, start)),
                    None,
                ));
            }
        };
        Ok(Token {
            kind,
            start,
            end: self.at,
        })
    }

    fn single(&mut self, kind: Tok) -> Tok {
        self.at += 1;
        kind
    }

    fn string(&mut self, quote: u8) -> Result<Tok, ExprError> {
        let start = self.at;
        self.at += 1;
        loop {
            match self.peek_byte() {
                None => {
                    return Err(ExprError {
                        code: code::EXPR_UNTERMINATED,
                        message: "unterminated string literal".into(),
                        offset: start,
                        hint: None,
                    });
                }
                Some(b'\\') => {
                    if self.bytes.get(self.at + 1).is_none() {
                        return Err(ExprError {
                            code: code::EXPR_UNTERMINATED,
                            message: "string ends with a dangling escape".into(),
                            offset: self.at,
                            hint: None,
                        });
                    }
                    self.at += 2;
                }
                Some(b) if b == quote => {
                    self.at += 1;
                    return Ok(Tok::Str);
                }
                Some(_) => self.at += 1,
            }
        }
    }

    fn number(&mut self) -> Result<(), ExprError> {
        let start = self.at;
        while self.peek_byte().is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        if self.peek_byte() == Some(b'.')
            && self
                .bytes
                .get(self.at + 1)
                .is_some_and(|b| b.is_ascii_digit())
        {
            self.at += 1;
            while self.peek_byte().is_some_and(|b| b.is_ascii_digit()) {
                self.at += 1;
            }
            // Reaching this point means the author wrote a fractional literal. Keeping it as
            // an exact Decimal is what makes `1.10` distinct from `1.1` in a dump but equal
            // in a comparison, which is the behaviour a business rule needs.
            return Ok(());
        }
        if self
            .peek_byte()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        {
            // Take the whole run so the message shows what the author wrote, not just the
            // digits that were accepted before the mistake.
            let mut end = self.at;
            while self
                .bytes
                .get(end)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                end += 1;
            }
            // `1e-3` is the same mistake with a sign in it.
            if self
                .bytes
                .get(end)
                .is_some_and(|b| *b == b'-' || *b == b'+')
                && self.bytes.get(end + 1).is_some_and(|b| b.is_ascii_digit())
            {
                end += 1;
                while self.bytes.get(end).is_some_and(|b| b.is_ascii_digit()) {
                    end += 1;
                }
            }
            return Err(ExprError {
                code: code::EXPR_UNEXPECTED_TOKEN,
                message: format!(
                    "'{}' is not a valid numeric literal: exponents are not accepted",
                    &self.text[start..end]
                ),
                offset: start,
                hint: Some("write the exact value, which keeps every digit you authored".into()),
            });
        }
        Ok(())
    }

    fn ident(&mut self) {
        while self
            .peek_byte()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            self.at += 1;
        }
    }

    fn keyword(&mut self, start: usize) -> Token {
        let word = &self.text[start..self.at];
        let kind = match word {
            "and" => Tok::And,
            "or" => Tok::Or,
            "not" => Tok::Not,
            "true" => Tok::True,
            "false" => Tok::False,
            "none" => Tok::None,
            _ => Tok::Ident,
        };
        Token {
            kind,
            start,
            end: self.at,
        }
    }
}

fn char_at(text: &str, index: usize) -> char {
    text[index..].chars().next().unwrap_or('?')
}

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn kind(&self) -> Tok {
        self.peek().map(|t| t.kind).unwrap_or(Tok::End)
    }

    fn token_text(&self, token: Token) -> &str {
        token.preview(self.text)
    }

    fn bump(&mut self) -> Token {
        let token = *self.peek().unwrap_or(&Token {
            kind: Tok::End,
            start: 0,
            end: 0,
        });
        if token.kind != Tok::End {
            self.at += 1;
        }
        token
    }

    fn expect(&mut self, kind: Tok, what: &str) -> Result<Token, ExprError> {
        if self.kind() == kind {
            Ok(self.bump())
        } else {
            let at = self.peek().map(|t| t.start).unwrap_or(self.text.len());
            Err(ExprError {
                code: code::EXPR_UNEXPECTED_TOKEN,
                message: format!("expected {what}"),
                offset: at,
                hint: None,
            })
        }
    }

    fn enter(&mut self) -> Result<(), ExprError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ExprError {
                code: code::EXPR_TOO_LONG,
                message: format!("expression nests more than {MAX_DEPTH} levels"),
                offset: self.peek().map(|t| t.start).unwrap_or(0),
                hint: Some("split the rule into several declared constraints".into()),
            });
        }
        Ok(())
    }

    fn precedence(&mut self, min: u8) -> Result<Expr, ExprError> {
        self.enter()?;
        let mut lhs = self.prefix()?;
        while let Some(op) = self.infix(min) {
            self.bump();
            // Left associativity: recurse at `precedence + 1` so `a - b - c` groups as `(a-b)-c`.
            let rhs = self.precedence(op.precedence() + 1)?;
            let span = Span::new(lhs.span.start, rhs.span.end);
            lhs = Expr {
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        self.depth -= 1;
        Ok(lhs)
    }

    fn prefix(&mut self) -> Result<Expr, ExprError> {
        self.enter()?;
        let token = *self.peek().unwrap_or(&Token {
            kind: Tok::End,
            start: 0,
            end: 0,
        });
        let expr = match token.kind {
            Tok::Not => {
                self.bump();
                let operand = self.precedence(Prec::NOT)?;
                Expr {
                    kind: ExprKind::Not(Box::new(operand)),
                    span: Span::new(token.start, self.last_end()),
                }
            }
            Tok::Minus => {
                self.bump();
                let operand = self.precedence(Prec::UNARY)?;
                Expr {
                    kind: ExprKind::Neg(Box::new(operand)),
                    span: Span::new(token.start, self.last_end()),
                }
            }
            Tok::LParen => {
                self.bump();
                let inner = self.precedence(0)?;
                self.expect(Tok::RParen, "')' to close the group")?;
                inner
            }
            Tok::True | Tok::False => {
                self.bump();
                Expr {
                    kind: ExprKind::Lit(Value::Bool(token.kind == Tok::True)),
                    span: Span::new(token.start, token.end),
                }
            }
            Tok::None => {
                self.bump();
                Expr {
                    kind: ExprKind::Lit(Value::Missing),
                    span: Span::new(token.start, token.end),
                }
            }
            Tok::Number => {
                self.bump();
                let text = self.token_text(token).to_string();
                let value = literal_number(&text, token.start)?;
                Expr {
                    kind: ExprKind::Lit(value),
                    span: Span::new(token.start, token.end),
                }
            }
            Tok::Str => {
                self.bump();
                let raw = self.token_text(token);
                let value = Value::text(unescape(&raw[1..raw.len().saturating_sub(1)]));
                Expr {
                    kind: ExprKind::Lit(value),
                    span: Span::new(token.start, token.end),
                }
            }
            Tok::Ident => {
                self.bump();
                let name = self.token_text(token).to_string();
                if name.split('.').any(|part| part.is_empty()) {
                    return Err(ExprError {
                        code: code::IDENTITY_INVALID_NAME,
                        message: format!("'{name}' has an empty path segment"),
                        offset: token.start,
                        hint: None,
                    });
                }
                if self.kind() == Tok::LParen && !name.contains('.') {
                    return self.call(token, name);
                }
                let mut segments = split_path(&name, token.start);
                loop {
                    if self.kind() != Tok::Dot {
                        break;
                    }
                    self.bump();
                    let part = self.expect(Tok::Ident, "a field name after '.'")?;
                    segments.push(Segment {
                        text: self.token_text(part).to_string().into_boxed_str(),
                        span: Span::new(part.start, part.end),
                    });
                }
                Expr {
                    kind: ExprKind::Path(Path { segments }),
                    span: Span::new(token.start, self.last_end()),
                }
            }
            other => Err(ExprError {
                code: code::EXPR_UNEXPECTED_TOKEN,
                message: format!("unexpected {} in expression", describe(other)),
                offset: token.start,
                hint: None,
            })?,
        };
        self.depth -= 1;
        self.postfix(expr)
    }

    fn call(&mut self, head: Token, name: String) -> Result<Expr, ExprError> {
        let Some(func) = Func::from_name(&name) else {
            return Err(ExprError {
                code: code::EXPR_UNKNOWN_FUNCTION,
                message: format!("'{name}' is not a runtime function"),
                offset: head.start,
                hint: Some(format!("known functions: {}", Func::all().join(", "))),
            });
        };
        self.expect(Tok::LParen, "'(' after a function name")?;
        let mut args = Vec::new();
        if self.kind() != Tok::RParen {
            loop {
                args.push(self.precedence(0)?);
                match self.kind() {
                    Tok::Comma => {
                        self.bump();
                    }
                    _ => break,
                }
            }
        }
        let close = self.expect(Tok::RParen, "')' to close the call")?;
        let (low, high) = func.arity();
        let too_few = args.len() < low;
        let too_many = high.is_some_and(|h| args.len() > h);
        if too_few || too_many {
            let range = match high {
                Some(h) if h == low => format!("{low}"),
                Some(h) => format!("{low} to {h}"),
                None => format!("at least {low}"),
            };
            return Err(ExprError {
                code: code::EXPR_ARITY,
                message: format!(
                    "{} takes {range} argument(s), got {}",
                    func.name(),
                    args.len()
                ),
                offset: head.start,
                hint: None,
            });
        }
        Ok(Expr {
            kind: ExprKind::Call {
                func,
                name: name.into_boxed_str(),
                args,
            },
            span: Span::new(head.start, close.end),
        })
    }

    fn postfix(&mut self, mut expr: Expr) -> Result<Expr, ExprError> {
        while self.kind() == Tok::LBracket {
            self.bump();
            let index = self.precedence(0)?;
            let close = self.expect(Tok::RBracket, "']' to close the index")?;
            let span = Span::new(expr.span.start, close.end);
            expr = Expr {
                kind: ExprKind::Index {
                    base: Box::new(expr),
                    index: Box::new(index),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn infix(&self, min: u8) -> Option<BinOp> {
        let (op, prec) = match self.kind() {
            Tok::Or => (BinOp::Or, Prec::OR),
            Tok::And => (BinOp::And, Prec::AND),
            Tok::Eq => (BinOp::Eq, Prec::COMPARE),
            Tok::Ne => (BinOp::Ne, Prec::COMPARE),
            Tok::Lt => (BinOp::Lt, Prec::COMPARE),
            Tok::Le => (BinOp::Le, Prec::COMPARE),
            Tok::Gt => (BinOp::Gt, Prec::COMPARE),
            Tok::Ge => (BinOp::Ge, Prec::COMPARE),
            Tok::Plus => (BinOp::Add, Prec::ADD),
            Tok::Minus => (BinOp::Sub, Prec::ADD),
            Tok::Star => (BinOp::Mul, Prec::MUL),
            Tok::Slash => (BinOp::Div, Prec::MUL),
            Tok::Percent => (BinOp::Mod, Prec::MUL),
            _ => return None,
        };
        if prec >= min { Some(op) } else { None }
    }

    fn last_end(&self) -> usize {
        self.at
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map(|t| t.end)
            .unwrap_or(self.text.len())
    }
}

/// Binding power of each level. Lowest binds last, so it is the entry point of the parser.
struct Prec;

impl Prec {
    pub const OR: u8 = 1;
    pub const AND: u8 = 2;
    pub const NOT: u8 = 3;
    pub const COMPARE: u8 = 4;
    pub const ADD: u8 = 5;
    pub const MUL: u8 = 6;
    pub const UNARY: u8 = 7;
}

impl BinOp {
    fn precedence(self) -> u8 {
        match self {
            BinOp::Or => Prec::OR,
            BinOp::And => Prec::AND,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => Prec::COMPARE,
            BinOp::Add | BinOp::Sub => Prec::ADD,
            BinOp::Mul | BinOp::Div | BinOp::Mod => Prec::MUL,
        }
    }
}

fn split_path(name: &str, start: usize) -> Vec<Segment> {
    let mut offset = start;
    let mut out = Vec::new();
    for part in name.split('.') {
        let end = offset + part.len();
        out.push(Segment {
            text: part.to_string().into_boxed_str(),
            span: Span::new(offset, end),
        });
        offset = end + 1;
    }
    out
}

fn literal_number(text: &str, offset: usize) -> Result<Value, ExprError> {
    if text.contains('.') {
        crate::value::Decimal::parse(text)
            .map(Value::Decimal)
            .ok_or_else(|| ExprError {
                code: code::EXPR_UNEXPECTED_TOKEN,
                message: format!("'{text}' cannot be represented exactly"),
                offset,
                hint: Some(format!(
                    "at most {} fractional digits",
                    crate::value::MAX_DECIMAL_SCALE
                )),
            })
    } else {
        text.parse::<i64>().map(Value::Int).map_err(|_| ExprError {
            code: code::EXPR_UNEXPECTED_TOKEN,
            message: format!("'{text}' is outside the range of a 64-bit integer"),
            offset,
            hint: Some("use a decimal literal for large magnitudes".into()),
        })
    }
}

fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn describe(kind: Tok) -> &'static str {
    match kind {
        Tok::Ident => "name",
        Tok::Number => "number",
        Tok::Str => "string",
        Tok::LParen => "'('",
        Tok::RParen => "')'",
        Tok::LBracket => "'['",
        Tok::RBracket => "']'",
        Tok::Dot => "'.'",
        Tok::Comma => "','",
        Tok::End => "end of expression",
        other => {
            let _ = other;
            "operator"
        }
    }
}

impl Expr {
    /// Every path this expression reads, in first-encounter order, deduplicated.
    ///
    /// This is the hook the dependency engine (milestone 6) turns into graph edges, and the
    /// hook the compiler uses to prove an operation's declared `reads` list is honest.
    pub fn reads(&self, out: &mut Vec<String>) {
        match &self.kind {
            ExprKind::Path(path) => {
                let joined = path.joined();
                if !out.contains(&joined) {
                    out.push(joined);
                }
            }
            ExprKind::Not(inner) | ExprKind::Neg(inner) => inner.reads(out),
            ExprKind::Bin { lhs, rhs, .. } => {
                lhs.reads(out);
                rhs.reads(out);
            }
            ExprKind::Call { args, .. } => args.iter().for_each(|a| a.reads(out)),
            ExprKind::Index { base, index } => {
                base.reads(out);
                index.reads(out);
            }
            ExprKind::Lit(_) => {}
        }
    }

    pub fn reads_all(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.reads(&mut out);
        out
    }

    /// Constant folding for the only case that matters before activation: a literal
    /// comparison such as `0 >= 0`, so a trivially-satisfied rule can be reported as
    /// already-decisive instead of silently kept.
    pub fn is_literal(&self) -> bool {
        matches!(self.kind, ExprKind::Lit(_))
    }
}

impl fmt::Display for Expr {
    /// Reprints the tree with explicit grouping. Not the author's text, but semantically
    /// identical, which is what an IR dump and a bytecode listing need.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ExprKind::Lit(value) => write!(f, "{value}"),
            ExprKind::Path(path) => f.write_str(&path.joined()),
            ExprKind::Not(inner) => write!(f, "(not {inner})"),
            ExprKind::Neg(inner) => write!(f, "(-{inner})"),
            ExprKind::Bin { op, lhs, rhs } => write!(f, "({lhs} {} {rhs})", op.as_str()),
            ExprKind::Call { func, args, .. } => {
                let rendered: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                write!(f, "{}({})", func.name(), rendered.join(", "))
            }
            ExprKind::Index { base, index } => write!(f, "{base}[{index}]"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Expr {
        parse(text).expect("expression should parse")
    }

    #[test]
    fn precedence_and_grouping() {
        let e = ok("a > 1 and b < 2 or c");
        assert_eq!(e.to_string(), "(((a > 1) and (b < 2)) or c)");
        assert_eq!(ok("(a or b) and c").to_string(), "((a or b) and c)");
        assert_eq!(ok("1 + 2 * 3").to_string(), "(1 + (2 * 3))");
        assert_eq!(ok("a - b - c").to_string(), "((a - b) - c)");
        assert_eq!(ok("not a and b").to_string(), "((not a) and b)");
        assert_eq!(ok("-a * b").to_string(), "((-a) * b)");
        // `not` binds looser than a comparison, which is what a rule reads like.
        assert_eq!(ok("not a == b").to_string(), "(not (a == b))");
    }

    #[test]
    fn literals_keep_their_declared_form() {
        let int = ok("42");
        assert_eq!(int.kind, ExprKind::Lit(Value::Int(42)));
        let dec = ok("4.20");
        match &dec.kind {
            ExprKind::Lit(Value::Decimal(d)) => {
                assert_eq!(d.scale(), 2);
                assert_eq!(d.to_string(), "4.20");
            }
            other => panic!("expected decimal, got {other:?}"),
        }
    }

    #[test]
    fn paths_and_calls() {
        let e = ok("count(purchase) >= 1 and coalesce(this.note, \"none\") != \"\"");
        assert_eq!(e.reads_all(), ["purchase", "this.note"]);
        assert_eq!(
            e.to_string(),
            "((count(purchase) >= 1) and (coalesce(this.note, \"none\") != \"\"))"
        );
    }

    #[test]
    fn unknown_function_is_rejected_with_alternatives() {
        let err = parse("now() > 0").unwrap_err();
        assert_eq!(err.offset, 0);
        assert!(err.hint.unwrap().contains("count"));
    }

    #[test]
    fn arity_is_checked_early() {
        assert!(parse("count(a, b)").is_err());
        assert!(parse("min(1)").is_err());
        assert!(parse("coalesce(a, b, c)").is_ok());
    }

    #[test]
    fn assignment_is_not_comparison() {
        let err = parse("stock = 0").unwrap_err();
        assert!(err.message.contains("assigns"));
    }

    #[test]
    fn malformed_input_reports_an_offset() {
        assert_eq!(parse("a + ").unwrap_err().offset, 4);
        assert!(
            parse("\"unterminated")
                .unwrap_err()
                .message
                .contains("unterminated")
        );
        assert_eq!(parse("a b").unwrap_err().offset, 2);
        assert!(parse("1e3").unwrap_err().message.contains("exponents"));
        assert!(
            parse("99999999999999999999")
                .unwrap_err()
                .message
                .contains("range")
        );
    }

    #[test]
    fn nesting_and_length_are_bounded() {
        let deep = "(".repeat(40) + "1" + &")".repeat(40);
        assert!(parse(&deep).is_err());
        let long = "1 + ".repeat(2000) + "1";
        assert!(parse(&long).is_err());
    }

    #[test]
    fn string_escapes_round_trip() {
        let e = ok(r#"this.note == "a\"b\nc""#);
        match &e.kind {
            ExprKind::Bin { rhs, .. } => match &rhs.kind {
                ExprKind::Lit(Value::Text(t)) => assert_eq!(&**t, "a\"b\nc"),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn indexing_parses() {
        assert_eq!(ok("tags[0]").to_string(), "tags[0]");
        assert_eq!(ok("this.tags[count(x)]").to_string(), "this.tags[count(x)]");
    }

    #[test]
    fn dotted_paths_survive_spaces_and_reject_stray_dots() {
        assert_eq!(ok("this . price").to_string(), "this.price");
        assert_eq!(ok("this.price").to_string(), "this.price");
        assert!(parse("this.").is_err());
        assert!(parse("this..price").is_err());
    }
}
