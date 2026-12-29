use anyhow::{bail, Result};

pub(crate) const DEFAULT_SCORE_FORMULA: &str = "winrate + app";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ScoreMetrics {
    pub(crate) winrate: f64,
    pub(crate) app: f64,
    pub(crate) apl: f64,
    pub(crate) bpp: f64,
    pub(crate) b2b_break: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScoreFormula {
    source: String,
    expr: Expr,
}

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Number(f64),
    Term(Term),
    Neg(Box<Expr>),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Div(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Term {
    Winrate,
    App,
    Apl,
    Bpp,
    B2bBreak,
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            position: 0,
        }
    }

    fn skip_whitespace(&mut self) {
        while self
            .bytes
            .get(self.position)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.position += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn parse_expr(&mut self) -> Result<Expr> {
        let mut expr = self.parse_term()?;
        loop {
            self.skip_whitespace();
            let operator = match self.peek() {
                Some(b'+') => b'+',
                Some(b'-') => b'-',
                _ => break,
            };
            self.position += 1;
            let right = self.parse_term()?;
            expr = if operator == b'+' {
                Expr::Add(Box::new(expr), Box::new(right))
            } else {
                Expr::Sub(Box::new(expr), Box::new(right))
            };
        }
        Ok(expr)
    }

    fn parse_term(&mut self) -> Result<Expr> {
        let mut expr = self.parse_unary()?;
        loop {
            self.skip_whitespace();
            let operator = match self.peek() {
                Some(b'*') => b'*',
                Some(b'/') => b'/',
                _ => break,
            };
            self.position += 1;
            let right = self.parse_unary()?;
            expr = if operator == b'*' {
                Expr::Mul(Box::new(expr), Box::new(right))
            } else {
                Expr::Div(Box::new(expr), Box::new(right))
            };
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        self.skip_whitespace();
        match self.peek() {
            Some(b'+') => {
                self.position += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.position += 1;
                Ok(Expr::Neg(Box::new(self.parse_unary()?)))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        self.skip_whitespace();
        match self.peek() {
            Some(b'(') => {
                self.position += 1;
                let expr = self.parse_expr()?;
                self.skip_whitespace();
                if self.peek() != Some(b')') {
                    bail!(
                        "invalid score formula: expected ')' at position {}",
                        self.position + 1
                    );
                }
                self.position += 1;
                Ok(expr)
            }
            Some(byte) if byte.is_ascii_digit() || byte == b'.' => self.parse_number(),
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' => self.parse_term_name(),
            Some(byte) => bail!(
                "invalid score formula: unexpected '{}' at position {}",
                char::from(byte),
                self.position + 1
            ),
            None => bail!("invalid score formula: expected an expression"),
        }
    }

    fn parse_number(&mut self) -> Result<Expr> {
        let start = self.position;
        let mut has_digit = false;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            has_digit = true;
            self.position += 1;
        }
        if self.peek() == Some(b'.') {
            self.position += 1;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                has_digit = true;
                self.position += 1;
            }
        }
        if !has_digit {
            bail!(
                "invalid score formula: expected a number at position {}",
                start + 1
            );
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.position += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.position += 1;
            }
            let exponent_start = self.position;
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.position += 1;
            }
            if self.position == exponent_start {
                bail!(
                    "invalid score formula: expected an exponent at position {}",
                    exponent_start + 1
                );
            }
        }
        let text = &self.input[start..self.position];
        let value: f64 = text
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid score formula number {text:?}"))?;
        if !value.is_finite() {
            bail!("invalid score formula number {text:?} is not finite");
        }
        Ok(Expr::Number(value))
    }

    fn parse_term_name(&mut self) -> Result<Expr> {
        let start = self.position;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            self.position += 1;
        }
        let name = &self.input[start..self.position];
        let term = match name {
            "winrate" => Term::Winrate,
            "app" => Term::App,
            "apl" => Term::Apl,
            "bpp" => Term::Bpp,
            "b2b_break" => Term::B2bBreak,
            _ => bail!(
                "invalid score formula: unknown term {name:?} (available: winrate, app, apl, bpp, b2b_break)"
            ),
        };
        Ok(Expr::Term(term))
    }
}

fn evaluate_expr(expr: &Expr, metrics: &ScoreMetrics) -> Result<f64> {
    let value = match expr {
        Expr::Number(value) => *value,
        Expr::Term(term) => match term {
            Term::Winrate => metrics.winrate,
            Term::App => metrics.app,
            Term::Apl => metrics.apl,
            Term::Bpp => metrics.bpp,
            Term::B2bBreak => metrics.b2b_break,
        },
        Expr::Neg(inner) => -evaluate_expr(inner, metrics)?,
        Expr::Add(left, right) => evaluate_expr(left, metrics)? + evaluate_expr(right, metrics)?,
        Expr::Sub(left, right) => evaluate_expr(left, metrics)? - evaluate_expr(right, metrics)?,
        Expr::Mul(left, right) => evaluate_expr(left, metrics)? * evaluate_expr(right, metrics)?,
        Expr::Div(left, right) => {
            let divisor = evaluate_expr(right, metrics)?;
            if divisor == 0.0 {
                bail!("score formula divides by zero");
            }
            evaluate_expr(left, metrics)? / divisor
        }
    };
    if !value.is_finite() {
        bail!("score formula produced a non-finite value");
    }
    Ok(value)
}

impl ScoreFormula {
    pub(crate) fn parse(source: &str) -> Result<Self> {
        let trimmed = source.trim();
        if trimmed.is_empty() {
            bail!("invalid score formula: must not be empty");
        }
        let mut parser = Parser::new(trimmed);
        let expr = parser.parse_expr()?;
        parser.skip_whitespace();
        if parser.position != trimmed.len() {
            let unexpected = trimmed[parser.position..].chars().next().unwrap_or('?');
            bail!(
                "invalid score formula: unexpected {unexpected:?} at position {}",
                parser.position + 1
            );
        }
        Ok(Self {
            source: trimmed.to_string(),
            expr,
        })
    }

    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    pub(crate) fn evaluate(&self, metrics: &ScoreMetrics) -> Result<f64> {
        evaluate_expr(&self.expr, metrics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> ScoreMetrics {
        ScoreMetrics {
            winrate: 0.5,
            app: 2.0,
            apl: 4.0,
            bpp: 0.25,
            b2b_break: 0.125,
        }
    }

    #[test]
    fn default_formula_matches_winrate_plus_app() {
        let formula = ScoreFormula::parse(DEFAULT_SCORE_FORMULA).unwrap();
        assert_eq!(formula.evaluate(&metrics()).unwrap(), 2.5);
    }

    #[test]
    fn arithmetic_precedence_unary_and_parentheses_work() {
        let values = metrics();
        let cases = [
            ("winrate + app", 2.5),
            ("winrate + app * 2", 4.5),
            ("(winrate + app) * 2", 5.0),
            ("app - apl", -2.0),
            ("-app + 1", -1.0),
            ("apl / 8", 0.5),
            ("bpp * 4 + b2b_break * 8", 2.0),
            ("1e1 / 4", 2.5),
            (" .5 + .5 ", 1.0),
            ("+app", 2.0),
        ];
        for (source, want) in cases {
            let formula = ScoreFormula::parse(source).unwrap();
            let got = formula.evaluate(&values).unwrap();
            assert!((got - want).abs() < 1e-12, "{source}: {got} != {want}");
        }
    }

    #[test]
    fn parse_rejects_malformed_and_unknown_terms() {
        for source in [
            "",
            "   ",
            "winrate +",
            "winrate + unknown",
            "app ** 2",
            "(winrate + app",
            "winrate + app)",
            "1.2.3",
            "1e",
            "2 3",
            "winrate @ app",
        ] {
            assert!(ScoreFormula::parse(source).is_err(), "{source:?} accepted");
        }
        let error = ScoreFormula::parse("nope").unwrap_err().to_string();
        assert!(error.contains("unknown term"), "{error}");
        assert!(error.contains("b2b_break"), "{error}");
    }

    #[test]
    fn evaluation_rejects_division_by_zero_and_nonfinite_results() {
        let formula = ScoreFormula::parse("app / (bpp - bpp)").unwrap();
        let error = formula.evaluate(&metrics()).unwrap_err().to_string();
        assert!(error.contains("divides by zero"), "{error}");
        let formula = ScoreFormula::parse("app * 1e308 * 1e308").unwrap();
        let error = formula.evaluate(&metrics()).unwrap_err().to_string();
        assert!(error.contains("non-finite"), "{error}");
    }
}
