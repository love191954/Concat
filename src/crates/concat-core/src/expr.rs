// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! A small, safe expression language for animating a clip's numbers.
//!
//! Expressions are deliberately a closed language: numbers, a handful of
//! variables (`t`/`time`, `duration`, `frame`, `fps`, `value`, `seed`, `pi`),
//! arithmetic, comparisons and a fixed set of pure functions. There are no
//! assignments, no loops, no member access and no access to the host. A bad
//! expression is an error string, never a panic and never a hang.
//!
//! Values are `f64`; booleans are `1.0` (true) and `0.0` (false).

use std::f64::consts::{PI, TAU};

/// The world an expression is evaluated in, at one instant of a clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Env {
    /// Seconds since the clip's own content time zero.
    pub t: f64,
    /// The clip's full length in seconds.
    pub duration: f64,
    /// The project's frame rate.
    pub fps: f64,
    /// The property's base value before the expression.
    pub value: f64,
    /// A stable per-property seed for `random()` and `wiggle()`.
    pub seed: f64,
}

impl Env {
    /// The same environment at another moment.
    pub fn at(&self, t: f64) -> Env {
        Env { t, ..*self }
    }
}

/// A compiled expression, ready to be evaluated many times.
#[derive(Clone, Debug)]
pub struct Expr {
    node: Node,
}

#[derive(Clone, Debug)]
enum Node {
    Num(f64),
    Var(Var),
    Unary(Unary, Box<Node>),
    Binary(Binary, Box<Node>, Box<Node>),
    Ternary(Box<Node>, Box<Node>, Box<Node>),
    Call(Func, Vec<Node>),
}

#[derive(Clone, Copy, Debug)]
enum Var {
    T,
    Duration,
    Frame,
    Fps,
    Value,
    Seed,
    Pi,
    Tau,
}

#[derive(Clone, Copy, Debug)]
enum Unary {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug)]
enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

#[derive(Clone, Copy, Debug)]
enum Func {
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sqrt,
    Abs,
    Floor,
    Ceil,
    Round,
    Sign,
    Exp,
    Ln,
    Log10,
    Pow,
    Min,
    Max,
    Clamp,
    Lerp,
    Smoothstep,
    Linear,
    Random,
    Noise,
    Wiggle,
    Loop,
}

impl Func {
    fn named(name: &str) -> Option<Func> {
        Some(match name {
            "sin" => Func::Sin,
            "cos" => Func::Cos,
            "tan" => Func::Tan,
            "asin" => Func::Asin,
            "acos" => Func::Acos,
            "atan" => Func::Atan,
            "atan2" => Func::Atan2,
            "sqrt" => Func::Sqrt,
            "abs" => Func::Abs,
            "floor" => Func::Floor,
            "ceil" => Func::Ceil,
            "round" => Func::Round,
            "sign" => Func::Sign,
            "exp" => Func::Exp,
            "ln" | "log" => Func::Ln,
            "log10" => Func::Log10,
            "pow" => Func::Pow,
            "min" => Func::Min,
            "max" => Func::Max,
            "clamp" => Func::Clamp,
            "lerp" | "mix" => Func::Lerp,
            "smoothstep" | "ease" => Func::Smoothstep,
            "linear" => Func::Linear,
            "random" => Func::Random,
            "noise" => Func::Noise,
            "wiggle" => Func::Wiggle,
            "loop" => Func::Loop,
            _ => return None,
        })
    }

    /// How many arguments this function takes, as `(least, most)`.
    fn arity(self) -> (usize, usize) {
        match self {
            Func::Sin
            | Func::Cos
            | Func::Tan
            | Func::Asin
            | Func::Acos
            | Func::Atan
            | Func::Sqrt
            | Func::Abs
            | Func::Floor
            | Func::Ceil
            | Func::Round
            | Func::Sign
            | Func::Exp
            | Func::Ln
            | Func::Log10 => (1, 1),
            Func::Atan2 | Func::Pow => (2, 2),
            Func::Min | Func::Max => (1, 8),
            Func::Clamp => (3, 3),
            Func::Lerp => (3, 3),
            Func::Smoothstep => (3, 3),
            Func::Linear => (5, 5),
            Func::Random => (0, 1),
            Func::Noise => (1, 2),
            Func::Wiggle => (1, 2),
            Func::Loop => (1, 3),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Func::Sin => "sin",
            Func::Cos => "cos",
            Func::Tan => "tan",
            Func::Asin => "asin",
            Func::Acos => "acos",
            Func::Atan => "atan",
            Func::Atan2 => "atan2",
            Func::Sqrt => "sqrt",
            Func::Abs => "abs",
            Func::Floor => "floor",
            Func::Ceil => "ceil",
            Func::Round => "round",
            Func::Sign => "sign",
            Func::Exp => "exp",
            Func::Ln => "ln",
            Func::Log10 => "log10",
            Func::Pow => "pow",
            Func::Min => "min",
            Func::Max => "max",
            Func::Clamp => "clamp",
            Func::Lerp => "lerp",
            Func::Smoothstep => "smoothstep",
            Func::Linear => "linear",
            Func::Random => "random",
            Func::Noise => "noise",
            Func::Wiggle => "wiggle",
            Func::Loop => "loop",
        }
    }
}

/// The longest source accepted, in characters.
const MAX_SOURCE: usize = 512;
/// The deepest nesting accepted, so a hostile input cannot exhaust the stack.
const MAX_DEPTH: usize = 32;

/// Compiles `source`, reporting an error with a short message when it is not
/// valid. An empty expression is an error; use `None` to remove one.
pub fn compile(source: &str) -> Result<Expr, String> {
    let text = source.trim();
    if text.is_empty() {
        return Err("expression is empty".to_owned());
    }
    if text.chars().count() > MAX_SOURCE {
        return Err(format!("expression is longer than {MAX_SOURCE} characters"));
    }
    let tokens = lex(text)?;
    let mut parser = Parser {
        tokens: &tokens,
        at: 0,
        depth: 0,
    };
    let node = parser.expression()?;
    if let Some(token) = tokens.get(parser.at) {
        return Err(format!(
            "unexpected {} after the expression",
            token.describe()
        ));
    }
    Ok(Expr { node })
}

/// Checks that `source` compiles without evaluating it.
pub fn check(source: &str) -> Result<(), String> {
    compile(source).map(|_| ())
}

/// Compiles and evaluates `source` in `env`.
pub fn eval(source: &str, env: &Env) -> Result<f64, String> {
    compile(source)?.eval(env)
}

impl Expr {
    /// Evaluates the expression. Non-finite results (division by zero, a
    /// logarithm of a negative number, an overflowing power) are errors.
    pub fn eval(&self, env: &Env) -> Result<f64, String> {
        let value = evaluate(&self.node, env, 0)?;
        if value.is_finite() {
            Ok(value)
        } else {
            Err("result is not a finite number".to_owned())
        }
    }

    /// Evaluates defensively: any error or non-finite value falls back to
    /// the property's base value.
    pub fn evaluate(&self, env: &Env) -> f64 {
        self.eval(env)
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or(env.value)
    }
}

#[derive(Clone, Debug)]
enum Token {
    Num(f64),
    Ident(String),
    Op(&'static str),
    LParen,
    RParen,
    Comma,
    Question,
    Colon,
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Token::Num(n) => format!("number `{n}`"),
            Token::Ident(name) => format!("name `{name}`"),
            Token::Op(op) => format!("operator `{op}`"),
            Token::LParen => "`(`".to_owned(),
            Token::RParen => "`)`".to_owned(),
            Token::Comma => "`,`".to_owned(),
            Token::Question => "`?`".to_owned(),
            Token::Colon => "`:`".to_owned(),
        }
    }
}

fn lex(text: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let save = i;
                i += 1;
                if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                    i += 1;
                }
                let digits = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i == digits {
                    i = save;
                }
            }
            let raw: String = chars[start..i].iter().collect();
            let number = raw
                .parse::<f64>()
                .map_err(|_| format!("`{raw}` is not a number"))?;
            if !number.is_finite() {
                return Err(format!("`{raw}` is too large"));
            }
            out.push(Token::Num(number));
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let name: String = chars[start..i].iter().collect();
            out.push(Token::Ident(name.to_ascii_lowercase()));
            continue;
        }
        let next = chars.get(i + 1).copied();
        let two = match (c, next) {
            ('<', Some('=')) => Some("<="),
            ('>', Some('=')) => Some(">="),
            ('=', Some('=')) => Some("=="),
            ('!', Some('=')) => Some("!="),
            ('&', Some('&')) => Some("&&"),
            ('|', Some('|')) => Some("||"),
            _ => None,
        };
        if let Some(op) = two {
            out.push(Token::Op(op));
            i += 2;
            continue;
        }
        match c {
            '+' => out.push(Token::Op("+")),
            '-' => out.push(Token::Op("-")),
            '*' => out.push(Token::Op("*")),
            '/' => out.push(Token::Op("/")),
            '%' => out.push(Token::Op("%")),
            '^' => out.push(Token::Op("^")),
            '<' => out.push(Token::Op("<")),
            '>' => out.push(Token::Op(">")),
            '!' => out.push(Token::Op("!")),
            '(' => out.push(Token::LParen),
            ')' => out.push(Token::RParen),
            ',' => out.push(Token::Comma),
            '?' => out.push(Token::Question),
            ':' => out.push(Token::Colon),
            _ => return Err(format!("unexpected character `{c}` at position {i}")),
        }
        i += 1;
    }
    Ok(out)
}

struct Parser<'a> {
    tokens: &'a [Token],
    at: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.at)
    }

    fn take_op(&mut self, op: &str) -> bool {
        if matches!(self.peek(), Some(Token::Op(held)) if *held == op) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn take(&mut self, token: &Token) -> bool {
        let same = match (self.peek(), token) {
            (Some(Token::LParen), Token::LParen) => true,
            (Some(Token::RParen), Token::RParen) => true,
            (Some(Token::Comma), Token::Comma) => true,
            (Some(Token::Question), Token::Question) => true,
            (Some(Token::Colon), Token::Colon) => true,
            _ => false,
        };
        if same {
            self.at += 1;
        }
        same
    }

    fn expect(&mut self, token: &Token) -> Result<(), String> {
        if self.take(token) {
            return Ok(());
        }
        let wanted = token.describe();
        Err(match self.peek() {
            Some(found) => format!("expected {wanted}, found {}", found.describe()),
            None => format!("expected {wanted}, found the end"),
        })
    }

    fn nested<F>(&mut self, body: F) -> Result<Node, String>
    where
        F: FnOnce(&mut Self) -> Result<Node, String>,
    {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("expression is nested too deeply".to_owned());
        }
        let result = body(self);
        self.depth -= 1;
        result
    }

    fn expression(&mut self) -> Result<Node, String> {
        self.ternary()
    }

    fn ternary(&mut self) -> Result<Node, String> {
        let condition = self.or()?;
        if self.take(&Token::Question) {
            let yes = self.nested(Self::expression)?;
            self.expect(&Token::Colon)?;
            let no = self.nested(Self::ternary)?;
            return Ok(Node::Ternary(
                Box::new(condition),
                Box::new(yes),
                Box::new(no),
            ));
        }
        Ok(condition)
    }

    fn or(&mut self) -> Result<Node, String> {
        let mut left = self.and()?;
        while self.take_op("||") {
            let right = self.and()?;
            left = Node::Binary(Binary::Or, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Node, String> {
        let mut left = self.comparison()?;
        while self.take_op("&&") {
            let right = self.comparison()?;
            left = Node::Binary(Binary::And, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn comparison(&mut self) -> Result<Node, String> {
        let mut left = self.add()?;
        loop {
            let op = match self.peek() {
                Some(Token::Op(op)) if matches!(*op, "<" | "<=" | ">" | ">=" | "==" | "!=") => *op,
                _ => break,
            };
            self.at += 1;
            let right = self.add()?;
            let kind = match op {
                "<" => Binary::Lt,
                "<=" => Binary::Le,
                ">" => Binary::Gt,
                ">=" => Binary::Ge,
                "==" => Binary::Eq,
                _ => Binary::Ne,
            };
            left = Node::Binary(kind, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn add(&mut self) -> Result<Node, String> {
        let mut left = self.multiply()?;
        loop {
            let op = match self.peek() {
                Some(Token::Op("+")) => Binary::Add,
                Some(Token::Op("-")) => Binary::Sub,
                _ => break,
            };
            self.at += 1;
            let right = self.multiply()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn multiply(&mut self) -> Result<Node, String> {
        let mut left = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Op("*")) => Binary::Mul,
                Some(Token::Op("/")) => Binary::Div,
                Some(Token::Op("%")) => Binary::Rem,
                _ => break,
            };
            self.at += 1;
            let right = self.unary()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Node, String> {
        if self.take_op("-") {
            let inner = self.nested(Self::unary)?;
            return Ok(Node::Unary(Unary::Neg, Box::new(inner)));
        }
        if self.take_op("+") {
            return self.nested(Self::unary);
        }
        if self.take_op("!") {
            let inner = self.nested(Self::unary)?;
            return Ok(Node::Unary(Unary::Not, Box::new(inner)));
        }
        self.power()
    }

    fn power(&mut self) -> Result<Node, String> {
        let base = self.primary()?;
        if self.take_op("^") {
            let exponent = self.nested(Self::unary)?;
            return Ok(Node::Binary(
                Binary::Pow,
                Box::new(base),
                Box::new(exponent),
            ));
        }
        Ok(base)
    }

    fn primary(&mut self) -> Result<Node, String> {
        let Some(token) = self.peek() else {
            return Err("expression ends early".to_owned());
        };
        match token {
            Token::Num(number) => {
                let number = *number;
                self.at += 1;
                Ok(Node::Num(number))
            }
            Token::Ident(name) => {
                let name = name.clone();
                self.at += 1;
                if self.take(&Token::LParen) {
                    let Some(func) = Func::named(&name) else {
                        return Err(format!("unknown function `{name}`"));
                    };
                    let mut args = Vec::new();
                    if !self.take(&Token::RParen) {
                        loop {
                            args.push(self.nested(Self::expression)?);
                            if self.take(&Token::RParen) {
                                break;
                            }
                            self.expect(&Token::Comma)?;
                        }
                    }
                    let (least, most) = func.arity();
                    if args.len() < least || args.len() > most {
                        let wanted = if least == most {
                            format!("{least}")
                        } else {
                            format!("{least} to {most}")
                        };
                        return Err(format!(
                            "`{}` takes {wanted} argument(s), got {}",
                            func.name(),
                            args.len()
                        ));
                    }
                    return Ok(Node::Call(func, args));
                }
                let var = match name.as_str() {
                    "t" | "time" => Var::T,
                    "duration" | "dur" => Var::Duration,
                    "frame" => Var::Frame,
                    "fps" => Var::Fps,
                    "value" => Var::Value,
                    "seed" => Var::Seed,
                    "pi" => Var::Pi,
                    "tau" => Var::Tau,
                    _ => {
                        return Err(format!(
                            "unknown name `{name}` (use t, duration, frame, fps, value, seed or pi)"
                        ));
                    }
                };
                Ok(Node::Var(var))
            }
            Token::LParen => {
                self.at += 1;
                let inner = self.nested(Self::expression)?;
                self.expect(&Token::RParen)?;
                Ok(inner)
            }
            other => Err(format!("expected a value, found {}", other.describe())),
        }
    }
}

fn truthy(value: f64) -> bool {
    value != 0.0
}

fn evaluate(node: &Node, env: &Env, depth: usize) -> Result<f64, String> {
    if depth > MAX_DEPTH * 2 {
        return Err("expression is nested too deeply".to_owned());
    }
    Ok(match node {
        Node::Num(number) => *number,
        Node::Var(var) => match var {
            Var::T => env.t,
            Var::Duration => env.duration,
            Var::Frame => env.t * env.fps,
            Var::Fps => env.fps,
            Var::Value => env.value,
            Var::Seed => env.seed,
            Var::Pi => PI,
            Var::Tau => TAU,
        },
        Node::Unary(kind, inner) => {
            let value = evaluate(inner, env, depth + 1)?;
            match kind {
                Unary::Neg => -value,
                Unary::Not => f64::from(!truthy(value)),
            }
        }
        Node::Binary(Binary::And, left, right) => {
            if !truthy(evaluate(left, env, depth + 1)?) {
                0.0
            } else {
                f64::from(truthy(evaluate(right, env, depth + 1)?))
            }
        }
        Node::Binary(Binary::Or, left, right) => {
            if truthy(evaluate(left, env, depth + 1)?) {
                1.0
            } else {
                f64::from(truthy(evaluate(right, env, depth + 1)?))
            }
        }
        Node::Binary(kind, left, right) => {
            let a = evaluate(left, env, depth + 1)?;
            let b = evaluate(right, env, depth + 1)?;
            match kind {
                Binary::Add => a + b,
                Binary::Sub => a - b,
                Binary::Mul => a * b,
                Binary::Div => {
                    if b == 0.0 {
                        return Err("division by zero".to_owned());
                    }
                    a / b
                }
                Binary::Rem => {
                    if b == 0.0 {
                        return Err("division by zero".to_owned());
                    }
                    a % b
                }
                Binary::Pow => a.powf(b),
                Binary::Lt => f64::from(a < b),
                Binary::Le => f64::from(a <= b),
                Binary::Gt => f64::from(a > b),
                Binary::Ge => f64::from(a >= b),
                Binary::Eq => f64::from((a - b).abs() < 1e-9),
                Binary::Ne => f64::from((a - b).abs() >= 1e-9),
                Binary::And | Binary::Or => unreachable!("handled above"),
            }
        }
        Node::Ternary(condition, yes, no) => {
            if truthy(evaluate(condition, env, depth + 1)?) {
                evaluate(yes, env, depth + 1)?
            } else {
                evaluate(no, env, depth + 1)?
            }
        }
        Node::Call(func, args) => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(evaluate(arg, env, depth + 1)?);
            }
            call(*func, &values, env)?
        }
    })
}

/// A deterministic pseudo-random number in `[0, 1)` for `n`; the same `n`
/// and seed gives the same value every run, on every machine.
fn hash(n: f64, seed: f64) -> f64 {
    let x = (n * 127.1 + seed * 311.7 + 0.5).sin() * 43758.5453;
    let frac = x - x.floor();
    if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Smooth one-dimensional value noise in `[-1, 1]`, deterministic in `x`.
fn noise(x: f64, seed: f64) -> f64 {
    let base = x.floor();
    let f = x - base;
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash(base, seed);
    let b = hash(base + 1.0, seed);
    (a + (b - a) * u) * 2.0 - 1.0
}

fn call(func: Func, a: &[f64], env: &Env) -> Result<f64, String> {
    Ok(match func {
        Func::Sin => a[0].sin(),
        Func::Cos => a[0].cos(),
        Func::Tan => a[0].tan(),
        Func::Asin => a[0].asin(),
        Func::Acos => a[0].acos(),
        Func::Atan => a[0].atan(),
        Func::Atan2 => a[0].atan2(a[1]),
        Func::Sqrt => a[0].sqrt(),
        Func::Abs => a[0].abs(),
        Func::Floor => a[0].floor(),
        Func::Ceil => a[0].ceil(),
        Func::Round => a[0].round(),
        Func::Sign => {
            if a[0] > 0.0 {
                1.0
            } else if a[0] < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        Func::Exp => a[0].exp(),
        Func::Ln => a[0].ln(),
        Func::Log10 => a[0].log10(),
        Func::Pow => a[0].powf(a[1]),
        Func::Min => a.iter().copied().fold(f64::INFINITY, f64::min),
        Func::Max => a.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        Func::Clamp => a[0].clamp(a[1].min(a[2]), a[1].max(a[2])),
        Func::Lerp => a[0] + (a[1] - a[0]) * a[2],
        Func::Smoothstep => {
            let t = ((a[2] - a[0]) / (a[1] - a[0])).clamp(0.0, 1.0);
            a[0] + (a[1] - a[0]) * t * t * (3.0 - 2.0 * t)
        }
        Func::Linear => {
            // linear(t, t0, y0, t1, y1)
            let span = a[3] - a[1];
            if span.abs() < 1e-12 {
                a[4]
            } else {
                let u = ((a[0] - a[1]) / span).clamp(0.0, 1.0);
                a[2] + (a[4] - a[2]) * u
            }
        }
        Func::Random => {
            // With no argument the value is fixed for the property's seed;
            // `random(frame)` or `random(t)` varies with the argument.
            let n = a.first().copied().unwrap_or(env.seed);
            hash(n, env.seed)
        }
        Func::Noise => {
            let x = a[0] * a.get(1).copied().unwrap_or(1.0);
            noise(x, env.seed)
        }
        Func::Wiggle => {
            let freq = a[0];
            let amp = a.get(1).copied().unwrap_or(1.0);
            noise(env.t * freq, env.seed) * amp
        }
        Func::Loop => {
            let period = a[0];
            if period <= 0.0 {
                return Err("loop() needs a period above zero".to_owned());
            }
            let phase = (env.t / period).rem_euclid(1.0);
            match (a.get(1), a.get(2)) {
                (Some(lo), Some(hi)) => {
                    let tri = if phase < 0.5 {
                        phase * 2.0
                    } else {
                        (1.0 - phase) * 2.0
                    };
                    lo + (hi - lo) * tri
                }
                (Some(hi), None) => phase * hi,
                _ => phase,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(t: f64) -> Env {
        Env {
            t,
            duration: 10.0,
            fps: 30.0,
            value: 1.0,
            seed: 3.0,
        }
    }

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(eval("1 + 2 * 3", &env(0.0)).unwrap(), 7.0);
        assert_eq!(eval("(1 + 2) * 3", &env(0.0)).unwrap(), 9.0);
        assert_eq!(eval("2 ^ 3 ^ 2", &env(0.0)).unwrap(), 512.0);
        assert_eq!(eval("-2 ^ 2", &env(0.0)).unwrap(), -4.0);
        assert_eq!(eval("10 % 3", &env(0.0)).unwrap(), 1.0);
    }

    #[test]
    fn variables_and_functions() {
        assert_eq!(eval("t * fps + frame", &env(2.0)).unwrap(), 120.0);
        assert_eq!(eval("value + 0.5", &env(0.0)).unwrap(), 1.5);
        assert!((eval("sin(pi / 2)", &env(0.0)).unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(eval("clamp(3, 0, 1)", &env(0.0)).unwrap(), 1.0);
        assert_eq!(eval("duration > 5 ? 2 : 0", &env(0.0)).unwrap(), 2.0);
        assert_eq!(eval("linear(5, 0, 0, 10, 100)", &env(0.0)).unwrap(), 50.0);
    }

    #[test]
    fn deterministic_random_wiggle_and_loop() {
        let a = eval("random()", &env(1.0)).unwrap();
        let b = eval("random()", &env(9.0)).unwrap();
        assert_eq!(a, b, "random() is stable for the same seed");
        assert!((0.0..1.0).contains(&a));
        let w1 = eval("wiggle(2, 0.2)", &env(0.0)).unwrap();
        let w2 = eval("wiggle(2, 0.2)", &env(0.25)).unwrap();
        assert!(w1.abs() <= 0.2 && w2.abs() <= 0.2);
        assert_ne!(w1, w2);
        assert_eq!(eval("loop(2, 0, 10)", &env(0.0)).unwrap(), 0.0);
        assert_eq!(eval("loop(2, 0, 10)", &env(1.0)).unwrap(), 10.0);
        assert_eq!(eval("loop(2, 0, 10)", &env(2.0)).unwrap(), 0.0);
    }

    #[test]
    fn errors_are_reported_not_panics() {
        for bad in [
            "",
            "1 +",
            "foo(2)",
            "missing",
            "1 / 0",
            "sqrt(-1)",
            "sin(1, 2)",
            "((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))",
            "1 @ 2",
        ] {
            assert!(
                eval(bad, &env(0.0)).is_err(),
                "bad expression accepted: {bad}"
            );
        }
    }
}
