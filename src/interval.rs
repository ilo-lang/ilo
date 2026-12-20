//! Pure-Rust numeric interval + pairwise linear-inequality abstract interpreter
//! for `req` preconditions and `ens` postconditions.
//!
//! Replaces syntactic guard-pattern matching with sound abstract interpretation:
//! - Numeric intervals `[lo, hi]` with open/closed endpoint tracking and sound
//!   transfer functions for literals, `+`, `-`, `*`, `/`, unary `-`, `abs`,
//!   `min`, `max`, `clamp`, `len`, `sqrt`, `exp`, `flr`, `cel`, `rou`.
//! - Pairwise linear inequalities (`<`, `<=`, `=`, `!=`, `>=`, `>`) between
//!   variables, excluded constants (`x != c`), affine shifts (`x + c`), and
//!   text/bool equality & inequality facts.
//! - Sound `Stmt::Let` / `Stmt::Destructure` invalidation (reassignment updates
//!   the variable's interval and drops all stale pairwise relations & exclusions
//!   mentioning that variable) and conservative loop widening.
//! - Branch narrowing on `Stmt::Guard` (narrowing `then` by condition, `else`
//!   and post-early-return fallthrough by negated condition) and `Expr::Ternary`.
//! - Inter-procedural `req`/`ens` function summaries.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ast::{BinOp, Decl, Expr, Literal, Pattern, Program, SourceMap, Span, Spanned, Stmt, UnaryOp};

// ── Numeric Interval Domain ──────────────────────────────────────────────────

/// Numeric interval over ℝ (approximated soundly with finite `f64` endpoints).
///
/// `lo: None` represents `-∞`; `hi: None` represents `+∞`.
/// `lo_inclusive` / `hi_inclusive` distinguish closed `[` / `]` from open `(` / `)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub lo_inclusive: bool,
    pub hi_inclusive: bool,
}

fn canon_f64(v: f64) -> Option<f64> {
    if !v.is_finite() {
        None
    } else if v == 0.0 {
        Some(0.0) // normalize -0.0 to +0.0
    } else {
        Some(v)
    }
}

impl Interval {
    /// Unbounded interval `(-∞, +∞)`.
    pub const fn top() -> Self {
        Self {
            lo: None,
            hi: None,
            lo_inclusive: false,
            hi_inclusive: false,
        }
    }

    /// Empty (bottom / unreachable) interval `(1, 0)`.
    pub const fn empty() -> Self {
        Self {
            lo: Some(1.0),
            hi: Some(0.0),
            lo_inclusive: false,
            hi_inclusive: false,
        }
    }

    /// Singleton interval `[v, v]`. Non-finite values widen to `top()`.
    pub fn point(v: f64) -> Self {
        match canon_f64(v) {
            Some(c) => Self {
                lo: Some(c),
                hi: Some(c),
                lo_inclusive: true,
                hi_inclusive: true,
            },
            None => Self::top(),
        }
    }

    /// `[0, +∞)` — non-negative numbers (e.g. `abs`, `len`, `sqrt`).
    pub const fn non_negative() -> Self {
        Self {
            lo: Some(0.0),
            hi: None,
            lo_inclusive: true,
            hi_inclusive: false,
        }
    }

    /// `(0, +∞)` — strictly positive numbers (e.g. `exp`).
    pub const fn positive() -> Self {
        Self {
            lo: Some(0.0),
            hi: None,
            lo_inclusive: false,
            hi_inclusive: false,
        }
    }

    /// Construct a normalized interval from raw bounds.
    pub fn from_bounds(lo: Option<f64>, lo_inclusive: bool, hi: Option<f64>, hi_inclusive: bool) -> Self {
        let lo = lo.and_then(canon_f64);
        let hi = hi.and_then(canon_f64);
        Self {
            lo,
            hi,
            lo_inclusive: lo.is_some() && lo_inclusive,
            hi_inclusive: hi.is_some() && hi_inclusive,
        }
    }

    /// True if this interval contains no real numbers.
    pub fn is_empty(&self) -> bool {
        if let (Some(l), Some(h)) = (self.lo, self.hi) {
            l > h || (l == h && !(self.lo_inclusive && self.hi_inclusive))
        } else {
            false
        }
    }

    /// True if this interval is `(-∞, +∞)`.
    pub fn is_top(&self) -> bool {
        self.lo.is_none() && self.hi.is_none()
    }

    /// If this interval is a singleton `[c, c]`, return `Some(c)`.
    pub fn as_point(&self) -> Option<f64> {
        match (self.lo, self.hi) {
            (Some(l), Some(h)) if l == h && self.lo_inclusive && self.hi_inclusive => Some(l),
            _ => None,
        }
    }

    /// True if `v` lies inside this interval.
    pub fn contains(&self, v: f64) -> bool {
        if !v.is_finite() || self.is_empty() {
            return false;
        }
        let lo_ok = match self.lo {
            None => true,
            Some(l) => {
                if self.lo_inclusive {
                    v >= l
                } else {
                    v > l
                }
            }
        };
        let hi_ok = match self.hi {
            None => true,
            Some(h) => {
                if self.hi_inclusive {
                    v <= h
                } else {
                    v < h
                }
            }
        };
        lo_ok && hi_ok
    }

    pub fn is_non_negative(&self) -> bool {
        !self.is_empty() && self.lo.is_some_and(|l| l >= 0.0)
    }

    pub fn is_strictly_positive(&self) -> bool {
        !self.is_empty()
            && self
                .lo
                .is_some_and(|l| l > 0.0 || (l == 0.0 && !self.lo_inclusive))
    }

    pub fn is_non_positive(&self) -> bool {
        !self.is_empty() && self.hi.is_some_and(|h| h <= 0.0)
    }

    pub fn is_strictly_negative(&self) -> bool {
        !self.is_empty()
            && self
                .hi
                .is_some_and(|h| h < 0.0 || (h == 0.0 && !self.hi_inclusive))
    }

    /// Convex hull (least upper bound) of two intervals.
    pub fn join(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let (lo, lo_inc) = match (self.lo, other.lo) {
            (Some(a), Some(b)) => {
                if a < b {
                    (Some(a), self.lo_inclusive)
                } else if b < a {
                    (Some(b), other.lo_inclusive)
                } else {
                    (Some(a), self.lo_inclusive || other.lo_inclusive)
                }
            }
            _ => (None, false),
        };
        let (hi, hi_inc) = match (self.hi, other.hi) {
            (Some(a), Some(b)) => {
                if a > b {
                    (Some(a), self.hi_inclusive)
                } else if b > a {
                    (Some(b), other.hi_inclusive)
                } else {
                    (Some(a), self.hi_inclusive || other.hi_inclusive)
                }
            }
            _ => (None, false),
        };
        Self::from_bounds(lo, lo_inc, hi, hi_inc)
    }

    /// Intersection (greatest lower bound) of two intervals.
    pub fn meet(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        let (lo, lo_inc) = match (self.lo, other.lo) {
            (Some(a), Some(b)) => {
                if a > b {
                    (Some(a), self.lo_inclusive)
                } else if b > a {
                    (Some(b), other.lo_inclusive)
                } else {
                    (Some(a), self.lo_inclusive && other.lo_inclusive)
                }
            }
            (Some(a), None) => (Some(a), self.lo_inclusive),
            (None, Some(b)) => (Some(b), other.lo_inclusive),
            (None, None) => (None, false),
        };
        let (hi, hi_inc) = match (self.hi, other.hi) {
            (Some(a), Some(b)) => {
                if a < b {
                    (Some(a), self.hi_inclusive)
                } else if b < a {
                    (Some(b), other.hi_inclusive)
                } else {
                    (Some(a), self.hi_inclusive && other.hi_inclusive)
                }
            }
            (Some(a), None) => (Some(a), self.hi_inclusive),
            (None, Some(b)) => (Some(b), other.hi_inclusive),
            (None, None) => (None, false),
        };
        let res = Self::from_bounds(lo, lo_inc, hi, hi_inc);
        if res.is_empty() {
            Self::empty()
        } else {
            res
        }
    }

    /// Sound addition `self + other`.
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        let (lo, lo_inc) = match (self.lo, other.lo) {
            (Some(a), Some(b)) => match canon_f64(a + b) {
                Some(s) => (Some(s), self.lo_inclusive && other.lo_inclusive),
                None => (None, false),
            },
            _ => (None, false),
        };
        let (hi, hi_inc) = match (self.hi, other.hi) {
            (Some(a), Some(b)) => match canon_f64(a + b) {
                Some(s) => (Some(s), self.hi_inclusive && other.hi_inclusive),
                None => (None, false),
            },
            _ => (None, false),
        };
        Self::from_bounds(lo, lo_inc, hi, hi_inc)
    }

    /// Sound unary negation `-self`.
    #[allow(clippy::should_implement_trait)]
    pub fn neg(self) -> Self {
        if self.is_empty() {
            return Self::empty();
        }
        Self::from_bounds(
            self.hi.map(|h| -h),
            self.hi_inclusive,
            self.lo.map(|l| -l),
            self.lo_inclusive,
        )
    }

    /// Sound subtraction `self - other`.
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, other: Self) -> Self {
        self.add(other.neg())
    }

    /// Sound multiplication `self * other`.
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        if let Some(c) = self.as_point() {
            return other.scale_const(c);
        }
        if let Some(c) = other.as_point() {
            return self.scale_const(c);
        }
        if let (Some(al), Some(ah), Some(bl), Some(bh)) = (self.lo, self.hi, other.lo, other.hi) {
            let corners = [
                (al, self.lo_inclusive, bl, other.lo_inclusive),
                (al, self.lo_inclusive, bh, other.hi_inclusive),
                (ah, self.hi_inclusive, bl, other.lo_inclusive),
                (ah, self.hi_inclusive, bh, other.hi_inclusive),
            ];
            let mut min_val = f64::INFINITY;
            let mut min_inc = false;
            let mut max_val = f64::NEG_INFINITY;
            let mut max_inc = false;
            for (x, x_inc, y, y_inc) in corners {
                let prod = x * y;
                if !prod.is_finite() {
                    return Self::top();
                }
                let inc = (x == 0.0 && x_inc) || (y == 0.0 && y_inc) || (x_inc && y_inc);
                if prod < min_val {
                    min_val = prod;
                    min_inc = inc;
                } else if prod == min_val {
                    min_inc = min_inc || inc;
                }
                if prod > max_val {
                    max_val = prod;
                    max_inc = inc;
                } else if prod == max_val {
                    max_inc = max_inc || inc;
                }
            }
            return Self::from_bounds(Some(min_val), min_inc, Some(max_val), max_inc);
        }
        // Half-bounded sign-preserving cases.
        if self.is_non_negative() && other.is_non_negative() {
            let (lo, lo_inc) = match (self.lo, other.lo) {
                (Some(al), Some(bl)) => {
                    let prod = al * bl;
                    let inc = (al == 0.0 && self.lo_inclusive)
                        || (bl == 0.0 && other.lo_inclusive)
                        || (self.lo_inclusive && other.lo_inclusive);
                    (canon_f64(prod), inc)
                }
                _ => (Some(0.0), true),
            };
            let (hi, hi_inc) = match (self.hi, other.hi) {
                (Some(ah), Some(bh)) => (canon_f64(ah * bh), self.hi_inclusive && other.hi_inclusive),
                _ => (None, false),
            };
            return Self::from_bounds(lo, lo_inc, hi, hi_inc);
        }
        if self.is_non_positive() && other.is_non_positive() {
            return self.neg().mul(other.neg());
        }
        if self.is_non_negative() && other.is_non_positive() {
            return self.mul(other.neg()).neg();
        }
        if self.is_non_positive() && other.is_non_negative() {
            return self.neg().mul(other).neg();
        }
        Self::top()
    }

    fn scale_const(self, c: f64) -> Self {
        if !c.is_finite() {
            return Self::top();
        }
        if c == 0.0 {
            return Self::point(0.0);
        }
        if c > 0.0 {
            Self::from_bounds(
                self.lo.and_then(|l| canon_f64(l * c)),
                self.lo_inclusive,
                self.hi.and_then(|h| canon_f64(h * c)),
                self.hi_inclusive,
            )
        } else {
            Self::from_bounds(
                self.hi.and_then(|h| canon_f64(h * c)),
                self.hi_inclusive,
                self.lo.and_then(|l| canon_f64(l * c)),
                self.lo_inclusive,
            )
        }
    }

    /// Sound division `self / other`.
    #[allow(clippy::should_implement_trait)]
    pub fn div(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        if other.contains(0.0) {
            return Self::top();
        }
        if other.is_strictly_positive() {
            let (inv_lo, inv_lo_inc) = match other.hi {
                Some(h) if h > 0.0 => (canon_f64(1.0 / h), other.hi_inclusive),
                _ => (Some(0.0), false),
            };
            let (inv_hi, inv_hi_inc) = match other.lo {
                Some(l) if l > 0.0 => (canon_f64(1.0 / l), other.lo_inclusive),
                _ => (None, false),
            };
            let inv = Self::from_bounds(inv_lo, inv_lo_inc, inv_hi, inv_hi_inc);
            return self.mul(inv);
        }
        if other.is_strictly_negative() {
            return self.neg().div(other.neg());
        }
        Self::top()
    }

    /// Sound absolute value `abs(self)`.
    pub fn abs(self) -> Self {
        if self.is_empty() {
            return Self::empty();
        }
        if self.is_non_negative() {
            return self;
        }
        if self.is_non_positive() {
            return self.neg();
        }
        let (hi, hi_inc) = match (self.lo, self.hi) {
            (Some(l), Some(h)) => {
                let al = l.abs();
                let ah = h.abs();
                if al > ah {
                    (Some(al), self.lo_inclusive)
                } else if ah > al {
                    (Some(ah), self.hi_inclusive)
                } else {
                    (Some(al), self.lo_inclusive || self.hi_inclusive)
                }
            }
            _ => (None, false),
        };
        Self::from_bounds(Some(0.0), true, hi, hi_inc)
    }

    /// Sound `min(self, other)`.
    pub fn min(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        let (lo, lo_inc) = match (self.lo, other.lo) {
            (Some(a), Some(b)) => {
                if a < b {
                    (Some(a), self.lo_inclusive)
                } else if b < a {
                    (Some(b), other.lo_inclusive)
                } else {
                    (Some(a), self.lo_inclusive || other.lo_inclusive)
                }
            }
            _ => (None, false),
        };
        let (hi, hi_inc) = match (self.hi, other.hi) {
            (Some(a), Some(b)) => {
                if a < b {
                    (Some(a), self.hi_inclusive)
                } else if b < a {
                    (Some(b), other.hi_inclusive)
                } else {
                    (Some(a), self.hi_inclusive && other.hi_inclusive)
                }
            }
            (Some(a), None) => (Some(a), self.hi_inclusive),
            (None, Some(b)) => (Some(b), other.hi_inclusive),
            (None, None) => (None, false),
        };
        Self::from_bounds(lo, lo_inc, hi, hi_inc)
    }

    /// Sound `max(self, other)`.
    pub fn max(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        let (lo, lo_inc) = match (self.lo, other.lo) {
            (Some(a), Some(b)) => {
                if a > b {
                    (Some(a), self.lo_inclusive)
                } else if b > a {
                    (Some(b), other.lo_inclusive)
                } else {
                    (Some(a), self.lo_inclusive && other.lo_inclusive)
                }
            }
            (Some(a), None) => (Some(a), self.lo_inclusive),
            (None, Some(b)) => (Some(b), other.lo_inclusive),
            (None, None) => (None, false),
        };
        let (hi, hi_inc) = match (self.hi, other.hi) {
            (Some(a), Some(b)) => {
                if a > b {
                    (Some(a), self.hi_inclusive)
                } else if b > a {
                    (Some(b), other.hi_inclusive)
                } else {
                    (Some(a), self.hi_inclusive || other.hi_inclusive)
                }
            }
            _ => (None, false),
        };
        Self::from_bounds(lo, lo_inc, hi, hi_inc)
    }

    /// Sound `clamp(self, lo_bound, hi_bound)`.
    pub fn clamp(self, lo_bound: Self, hi_bound: Self) -> Self {
        if self.is_empty() || lo_bound.is_empty() || hi_bound.is_empty() {
            return Self::empty();
        }
        let max_then_min = self.max(lo_bound).min(hi_bound);
        let min_then_max = self.min(hi_bound).max(lo_bound);
        if Self::prove_rel(lo_bound, RelOp::Le, hi_bound) == Some(true) {
            min_then_max
        } else {
            max_then_min.join(min_then_max)
        }
    }

    /// Sound `sqrt(self)`.
    pub fn sqrt(self) -> Self {
        if self.is_empty() {
            return Self::empty();
        }
        let (lo, lo_inc) = match self.lo {
            Some(l) if l > 0.0 => (canon_f64(l.sqrt()), self.lo_inclusive),
            _ => (Some(0.0), true),
        };
        let (hi, hi_inc) = match self.hi {
            Some(h) if h >= 0.0 => (canon_f64(h.sqrt()), self.hi_inclusive),
            Some(_) => return Self::empty(),
            None => (None, false),
        };
        Self::from_bounds(lo, lo_inc, hi, hi_inc)
    }

    /// Sound `floor(self)`.
    pub fn floor(self) -> Self {
        if self.is_empty() {
            return Self::empty();
        }
        Self::from_bounds(
            self.lo.and_then(|l| canon_f64(l.floor())),
            true,
            self.hi.and_then(|h| canon_f64(h.floor())),
            true,
        )
    }

    /// Sound `ceil(self)`.
    pub fn ceil(self) -> Self {
        if self.is_empty() {
            return Self::empty();
        }
        Self::from_bounds(
            self.lo.and_then(|l| canon_f64(l.ceil())),
            true,
            self.hi.and_then(|h| canon_f64(h.ceil())),
            true,
        )
    }

    /// Sound `round(self)`.
    pub fn round(self) -> Self {
        if self.is_empty() {
            return Self::empty();
        }
        Self::from_bounds(
            self.lo.and_then(|l| canon_f64(l.round())),
            true,
            self.hi.and_then(|h| canon_f64(h.round())),
            true,
        )
    }

    /// Sound check whether `x op y` holds for ALL `x ∈ a, y ∈ b`.
    /// Returns `Some(true)` if guaranteed true, `Some(false)` if guaranteed false,
    /// `None` if indeterminate.
    pub fn prove_rel(a: Self, op: RelOp, b: Self) -> Option<bool> {
        if a.is_empty() || b.is_empty() {
            return None;
        }
        match op {
            RelOp::Lt => {
                if let (Some(ah), Some(bl)) = (a.hi, b.lo)
                    && (ah < bl || (ah == bl && !(a.hi_inclusive && b.lo_inclusive)))
                {
                    return Some(true);
                }
                if let (Some(al), Some(bh)) = (a.lo, b.hi)
                    && al >= bh
                {
                    return Some(false);
                }
                None
            }
            RelOp::Le => {
                if let (Some(ah), Some(bl)) = (a.hi, b.lo)
                    && ah <= bl
                {
                    return Some(true);
                }
                if let (Some(al), Some(bh)) = (a.lo, b.hi)
                    && (al > bh || (al == bh && !(a.lo_inclusive && b.hi_inclusive)))
                {
                    return Some(false);
                }
                None
            }
            RelOp::Gt => Self::prove_rel(b, RelOp::Lt, a),
            RelOp::Ge => Self::prove_rel(b, RelOp::Le, a),
            RelOp::Eq => {
                if let (Some(pa), Some(pb)) = (a.as_point(), b.as_point()) {
                    return Some(pa == pb);
                }
                if Self::prove_rel(a, RelOp::Lt, b) == Some(true)
                    || Self::prove_rel(a, RelOp::Gt, b) == Some(true)
                {
                    return Some(false);
                }
                None
            }
            RelOp::Ne => {
                if Self::prove_rel(a, RelOp::Lt, b) == Some(true)
                    || Self::prove_rel(a, RelOp::Gt, b) == Some(true)
                {
                    return Some(true);
                }
                if let (Some(pa), Some(pb)) = (a.as_point(), b.as_point()) {
                    return Some(pa != pb);
                }
                None
            }
        }
    }
}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return write!(f, "∅");
        }
        let lb = if self.lo_inclusive { '[' } else { '(' };
        let rb = if self.hi_inclusive { ']' } else { ')' };
        match (self.lo, self.hi) {
            (Some(l), Some(h)) => write!(f, "{lb}{l}, {h}{rb}"),
            (Some(l), None) => write!(f, "{lb}{l}, +inf)"),
            (None, Some(h)) => write!(f, "(-inf, {h}{rb}"),
            (None, None) => write!(f, "(-inf, +inf)"),
        }
    }
}

// ── Pairwise Relational Operators ────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RelOp {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

impl RelOp {
    pub fn from_binop(op: &BinOp) -> Option<Self> {
        match op {
            BinOp::LessThan => Some(Self::Lt),
            BinOp::LessOrEqual => Some(Self::Le),
            BinOp::Equals => Some(Self::Eq),
            BinOp::NotEquals => Some(Self::Ne),
            BinOp::GreaterOrEqual => Some(Self::Ge),
            BinOp::GreaterThan => Some(Self::Gt),
            _ => None,
        }
    }

    pub fn negate(self) -> Self {
        match self {
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Ge => Self::Lt,
            Self::Gt => Self::Le,
        }
    }

    pub fn flip(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Eq => Self::Eq,
            Self::Ne => Self::Ne,
            Self::Ge => Self::Le,
            Self::Gt => Self::Lt,
        }
    }

    /// True if `self` logically implies `target`.
    pub fn implies(self, target: Self) -> bool {
        match (self, target) {
            (a, b) if a == b => true,
            (Self::Lt, Self::Le | Self::Ne) => true,
            (Self::Gt, Self::Ge | Self::Ne) => true,
            (Self::Eq, Self::Le | Self::Ge) => true,
            _ => false,
        }
    }

    /// Transitive composition of `a self b` and `b rhs c`.
    pub fn compose(self, rhs: Self) -> Option<Self> {
        match (self, rhs) {
            (Self::Eq, r) | (r, Self::Eq) => Some(r),
            (Self::Lt, Self::Lt | Self::Le) | (Self::Le, Self::Lt) => Some(Self::Lt),
            (Self::Le, Self::Le) => Some(Self::Le),
            (Self::Gt, Self::Gt | Self::Ge) | (Self::Ge, Self::Gt) => Some(Self::Gt),
            (Self::Ge, Self::Ge) => Some(Self::Ge),
            _ => None,
        }
    }

    /// Least upper bound (join) across two control-flow branches.
    pub fn join(self, other: Self) -> Option<Self> {
        if self == other {
            return Some(self);
        }
        match (self, other) {
            (Self::Lt | Self::Eq | Self::Le, Self::Lt | Self::Eq | Self::Le) => Some(Self::Le),
            (Self::Gt | Self::Eq | Self::Ge, Self::Gt | Self::Eq | Self::Ge) => Some(Self::Ge),
            (Self::Lt | Self::Gt | Self::Ne, Self::Lt | Self::Gt | Self::Ne) => Some(Self::Ne),
            _ => None,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Eq => "=",
            Self::Ne => "!=",
            Self::Ge => ">=",
            Self::Gt => ">",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PairwiseRel {
    pub lhs: String,
    pub op: RelOp,
    pub rhs: String,
}

// ── Function Summaries & Contract Obligations ────────────────────────────────

/// Inter-procedural contract summary for a function declaration.
#[derive(Debug, Clone)]
pub struct FnSummary {
    pub params: Vec<String>,
    pub precondition: Option<Expr>,
    pub postcondition: Option<Expr>,
}

/// Structured contract obligation record surfaced by `verify::VerifyResult`,
/// `ilo check --obligations --json`, and `ilo_sandbox_run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractObligation {
    pub function: String,
    pub kind: String,
    pub target: Option<String>,
    pub expr: String,
    pub status: String,
    pub reason: String,
    pub line: usize,
}

/// Warning emitted for any `"runtime-checked"` obligation (`ILO-W030`).
#[derive(Debug, Clone)]
pub struct ContractWarning {
    pub function: String,
    pub message: String,
    pub hint: String,
    pub span: Span,
}

/// Combined output of the contract abstract interpreter pass.
#[derive(Debug, Clone, Default)]
pub struct ContractAnalysis {
    pub obligations: Vec<ContractObligation>,
    pub warnings: Vec<ContractWarning>,
}

#[derive(Debug, Clone)]
pub struct ProofOutcome {
    pub proved: bool,
    pub reason: String,
}

impl ProofOutcome {
    fn proved(reason: impl Into<String>) -> Self {
        Self {
            proved: true,
            reason: reason.into(),
        }
    }

    fn unproved(reason: impl Into<String>) -> Self {
        Self {
            proved: false,
            reason: reason.into(),
        }
    }
}

// ── Abstract Environment ─────────────────────────────────────────────────────

const MAX_PAIRWISE_RELATIONS: usize = 128;

/// Abstract environment mapping variables to numeric intervals, excluded
/// constants, text/bool facts, and pairwise linear inequalities.
#[derive(Debug, Clone, Default)]
pub struct AbstractEnv {
    pub intervals: HashMap<String, Interval>,
    pub excluded_nums: HashMap<String, Vec<f64>>,
    pub eq_texts: HashMap<String, String>,
    pub excluded_texts: HashMap<String, Vec<String>>,
    pub eq_bools: HashMap<String, bool>,
    pub relations: Vec<PairwiseRel>,
    pub unreachable: bool,
}

impl AbstractEnv {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn interval_of(&self, var: &str) -> Interval {
        self.intervals
            .get(var)
            .copied()
            .unwrap_or_else(Interval::top)
    }

    pub fn set_interval(&mut self, var: &str, iv: Interval) {
        if iv.is_empty() {
            self.unreachable = true;
            self.intervals.insert(var.to_string(), Interval::empty());
            return;
        }
        let refined = self.apply_excluded_to_interval(var, iv);
        if refined.is_empty() {
            self.unreachable = true;
            self.intervals.insert(var.to_string(), Interval::empty());
        } else if refined.is_top() {
            self.intervals.remove(var);
        } else {
            self.intervals.insert(var.to_string(), refined);
        }
    }

    fn apply_excluded_to_interval(&self, var: &str, mut iv: Interval) -> Interval {
        let Some(excl) = self.excluded_nums.get(var) else {
            return iv;
        };
        for &c in excl {
            if iv.as_point() == Some(c) {
                return Interval::empty();
            }
            if iv.lo == Some(c) && iv.lo_inclusive {
                iv.lo_inclusive = false;
            }
            if iv.hi == Some(c) && iv.hi_inclusive {
                iv.hi_inclusive = false;
            }
            if iv.is_empty() {
                return Interval::empty();
            }
        }
        iv
    }

    fn exclude_num(&mut self, var: &str, c: f64) {
        let Some(c) = canon_f64(c) else {
            return;
        };
        let list = self.excluded_nums.entry(var.to_string()).or_default();
        if !list.contains(&c) {
            list.push(c);
        }
        let cur = self.interval_of(var);
        self.set_interval(var, cur);
    }

    pub fn is_num_excluded(&self, var: &str, c: f64) -> bool {
        let Some(c) = canon_f64(c) else {
            return false;
        };
        if !self.interval_of(var).contains(c) {
            return true;
        }
        self.excluded_nums
            .get(var)
            .is_some_and(|xs| xs.contains(&c))
    }

    /// Soundly invalidate all abstract facts about `var` (used before
    /// installing a reassigned binding or on destructuring/loop mutation).
    pub fn invalidate(&mut self, var: &str) {
        self.intervals.remove(var);
        self.excluded_nums.remove(var);
        self.eq_texts.remove(var);
        self.excluded_texts.remove(var);
        self.eq_bools.remove(var);
        self.relations.retain(|r| r.lhs != var && r.rhs != var);
    }

    /// Add pairwise relation `lhs op rhs` plus its symmetric counterpart,
    /// closure under 1-step transitivity, and interval bound propagation.
    pub fn add_relation(&mut self, lhs: &str, op: RelOp, rhs: &str) {
        if self.unreachable {
            return;
        }
        if lhs == rhs {
            if matches!(op, RelOp::Lt | RelOp::Gt | RelOp::Ne) {
                self.unreachable = true;
            }
            return;
        }
        let mut queue = vec![
            PairwiseRel {
                lhs: lhs.to_string(),
                op,
                rhs: rhs.to_string(),
            },
            PairwiseRel {
                lhs: rhs.to_string(),
                op: op.flip(),
                rhs: lhs.to_string(),
            },
        ];

        while let Some(rel) = queue.pop() {
            if rel.lhs == rel.rhs {
                if matches!(rel.op, RelOp::Lt | RelOp::Gt | RelOp::Ne) {
                    self.unreachable = true;
                    return;
                }
                continue;
            }
            // Check contradiction against existing relations on same pair.
            if self
                .relations
                .iter()
                .any(|existing| existing.lhs == rel.lhs && existing.rhs == rel.rhs && existing.op == rel.op.negate())
            {
                self.unreachable = true;
                return;
            }
            // Skip if an equal or stronger relation already exists.
            if self.relations.iter().any(|existing| {
                existing.lhs == rel.lhs && existing.rhs == rel.rhs && existing.op.implies(rel.op)
            }) {
                continue;
            }
            // Drop weaker relations superseded by `rel`.
            self.relations.retain(|existing| {
                !(existing.lhs == rel.lhs && existing.rhs == rel.rhs && rel.op.implies(existing.op))
            });
            if self.relations.len() >= MAX_PAIRWISE_RELATIONS {
                continue;
            }

            // Compute transitive consequences before inserting.
            let mut derived = Vec::new();
            for existing in &self.relations {
                if existing.lhs == rel.rhs
                    && existing.rhs != rel.lhs
                    && let Some(comp) = rel.op.compose(existing.op)
                {
                    derived.push(PairwiseRel {
                        lhs: rel.lhs.clone(),
                        op: comp,
                        rhs: existing.rhs.clone(),
                    });
                }
                if existing.rhs == rel.lhs
                    && existing.lhs != rel.rhs
                    && let Some(comp) = existing.op.compose(rel.op)
                {
                    derived.push(PairwiseRel {
                        lhs: existing.lhs.clone(),
                        op: comp,
                        rhs: rel.rhs.clone(),
                    });
                }
            }

            self.relations.push(rel.clone());
            self.propagate_interval_across(&rel);
            if self.unreachable {
                return;
            }
            for d in derived {
                if self.relations.len() + queue.len() < MAX_PAIRWISE_RELATIONS * 2 {
                    queue.push(d);
                }
            }
        }
    }

    fn propagate_interval_across(&mut self, rel: &PairwiseRel) {
        let iv_l = self.interval_of(&rel.lhs);
        let iv_r = self.interval_of(&rel.rhs);
        match rel.op {
            RelOp::Eq => {
                let both = iv_l.meet(iv_r);
                self.set_interval(&rel.lhs, both);
                self.set_interval(&rel.rhs, both);
                let excl_l = self.excluded_nums.get(&rel.lhs).cloned().unwrap_or_default();
                let excl_r = self.excluded_nums.get(&rel.rhs).cloned().unwrap_or_default();
                for c in excl_l {
                    self.exclude_num(&rel.rhs, c);
                }
                for c in excl_r {
                    self.exclude_num(&rel.lhs, c);
                }
            }
            RelOp::Lt => {
                if let Some(rh) = iv_r.hi {
                    let bound = Interval::from_bounds(None, false, Some(rh), false);
                    self.set_interval(&rel.lhs, iv_l.meet(bound));
                }
                if let Some(ll) = iv_l.lo {
                    let bound = Interval::from_bounds(Some(ll), false, None, false);
                    self.set_interval(&rel.rhs, iv_r.meet(bound));
                }
            }
            RelOp::Le => {
                if let Some(rh) = iv_r.hi {
                    let bound = Interval::from_bounds(None, false, Some(rh), iv_r.hi_inclusive);
                    self.set_interval(&rel.lhs, iv_l.meet(bound));
                }
                if let Some(ll) = iv_l.lo {
                    let bound = Interval::from_bounds(Some(ll), iv_l.lo_inclusive, None, false);
                    self.set_interval(&rel.rhs, iv_r.meet(bound));
                }
            }
            RelOp::Gt => {
                if let Some(rl) = iv_r.lo {
                    let bound = Interval::from_bounds(Some(rl), false, None, false);
                    self.set_interval(&rel.lhs, iv_l.meet(bound));
                }
                if let Some(lh) = iv_l.hi {
                    let bound = Interval::from_bounds(None, false, Some(lh), false);
                    self.set_interval(&rel.rhs, iv_r.meet(bound));
                }
            }
            RelOp::Ge => {
                if let Some(rl) = iv_r.lo {
                    let bound = Interval::from_bounds(Some(rl), iv_r.lo_inclusive, None, false);
                    self.set_interval(&rel.lhs, iv_l.meet(bound));
                }
                if let Some(lh) = iv_l.hi {
                    let bound = Interval::from_bounds(None, false, Some(lh), iv_l.hi_inclusive);
                    self.set_interval(&rel.rhs, iv_r.meet(bound));
                }
            }
            RelOp::Ne => {
                if let Some(c) = iv_r.as_point() {
                    self.exclude_num(&rel.lhs, c);
                }
                if let Some(c) = iv_l.as_point() {
                    self.exclude_num(&rel.rhs, c);
                }
            }
        }
    }

    pub fn has_relation(&self, lhs: &str, op: RelOp, rhs: &str) -> bool {
        if lhs == rhs {
            return matches!(op, RelOp::Eq | RelOp::Le | RelOp::Ge);
        }
        self.relations
            .iter()
            .any(|r| r.lhs == lhs && r.rhs == rhs && r.op.implies(op))
    }

    /// Soundly update `var` with the result of evaluating `expr` in the current
    /// environment, invalidating all stale relations & facts about `var` first.
    pub fn assign_expr(&mut self, var: &str, expr: &Expr, summaries: &HashMap<String, FnSummary>) {
        // 1. Evaluate RHS in the pre-assignment environment.
        let new_iv = self.eval_interval(expr, summaries);
        let mut copy_excl_nums: Vec<f64> = Vec::new();
        let mut copy_eq_text: Option<String> = None;
        let mut copy_excl_texts: Vec<String> = Vec::new();
        let mut copy_eq_bool: Option<bool> = None;
        let mut fresh_rels: Vec<(RelOp, String)> = Vec::new();

        match expr {
            Expr::Ref(src) if src != var => {
                fresh_rels.push((RelOp::Eq, src.clone()));
                if let Some(ex) = self.excluded_nums.get(src) {
                    copy_excl_nums = ex.clone();
                }
                copy_eq_text = self.eq_texts.get(src).cloned();
                if let Some(ex) = self.excluded_texts.get(src) {
                    copy_excl_texts = ex.clone();
                }
                copy_eq_bool = self.eq_bools.get(src).copied();
            }
            Expr::Literal(Literal::Text(s)) => {
                copy_eq_text = Some(s.clone());
            }
            Expr::Literal(Literal::Bool(b)) => {
                copy_eq_bool = Some(*b);
            }
            Expr::BinOp { op, left, right } => {
                if let Some((src, delta)) = extract_var_offset(op, left, right)
                    && src != var
                {
                    let rel = if delta > 0.0 {
                        RelOp::Gt
                    } else if delta < 0.0 {
                        RelOp::Lt
                    } else {
                        RelOp::Eq
                    };
                    fresh_rels.push((rel, src));
                }
            }
            Expr::Call { function, args, .. } => match (function.as_str(), args.as_slice()) {
                ("abs", [Expr::Ref(src)]) if src != var => {
                    fresh_rels.push((RelOp::Ge, src.clone()));
                }
                ("min", [a, b]) => {
                    if let Expr::Ref(va) = a
                        && va != var
                    {
                        fresh_rels.push((RelOp::Le, va.clone()));
                    }
                    if let Expr::Ref(vb) = b
                        && vb != var
                    {
                        fresh_rels.push((RelOp::Le, vb.clone()));
                    }
                }
                ("max", [a, b]) => {
                    if let Expr::Ref(va) = a
                        && va != var
                    {
                        fresh_rels.push((RelOp::Ge, va.clone()));
                    }
                    if let Expr::Ref(vb) = b
                        && vb != var
                    {
                        fresh_rels.push((RelOp::Ge, vb.clone()));
                    }
                }
                _ => {}
            },
            _ => {}
        }

        // 2. Invalidate all stale facts & pairwise relations involving `var`.
        self.invalidate(var);

        // 3. Install freshly derived facts.
        if !new_iv.is_top() {
            self.set_interval(var, new_iv);
        }
        for c in copy_excl_nums {
            self.exclude_num(var, c);
        }
        if let Some(s) = copy_eq_text {
            self.eq_texts.insert(var.to_string(), s);
        }
        if !copy_excl_texts.is_empty() {
            self.excluded_texts.insert(var.to_string(), copy_excl_texts);
        }
        if let Some(b) = copy_eq_bool {
            self.eq_bools.insert(var.to_string(), b);
        }
        for (op, other) in fresh_rels {
            self.add_relation(var, op, &other);
        }
    }

    /// Least upper bound (join) of two abstract environments at control-flow merge.
    pub fn join(&self, other: &Self) -> Self {
        if self.unreachable {
            return other.clone();
        }
        if other.unreachable {
            return self.clone();
        }
        let mut out = AbstractEnv::new();

        // Intervals: join only keys bounded in BOTH branches.
        for (k, iv_a) in &self.intervals {
            if let Some(iv_b) = other.intervals.get(k) {
                let joined = iv_a.join(*iv_b);
                if !joined.is_top() {
                    out.intervals.insert(k.clone(), joined);
                }
            }
        }

        // Excluded numeric constants: keep `c` if excluded in BOTH branches
        // (either explicitly or via interval exclusion).
        let mut all_excl_vars: HashSet<&str> = HashSet::new();
        for k in self.excluded_nums.keys() {
            all_excl_vars.insert(k.as_str());
        }
        for k in other.excluded_nums.keys() {
            all_excl_vars.insert(k.as_str());
        }
        for var in all_excl_vars {
            let mut kept = Vec::new();
            if let Some(xs) = self.excluded_nums.get(var) {
                for &c in xs {
                    if other.is_num_excluded(var, c) && !kept.contains(&c) {
                        kept.push(c);
                    }
                }
            }
            if let Some(xs) = other.excluded_nums.get(var) {
                for &c in xs {
                    if self.is_num_excluded(var, c) && !kept.contains(&c) {
                        kept.push(c);
                    }
                }
            }
            if !kept.is_empty() {
                out.excluded_nums.insert(var.to_string(), kept);
            }
        }

        // Text equality & exclusions.
        for (k, v) in &self.eq_texts {
            if other.eq_texts.get(k) == Some(v) {
                out.eq_texts.insert(k.clone(), v.clone());
            }
        }
        for (k, xs) in &self.excluded_texts {
            let kept: Vec<String> = xs
                .iter()
                .filter(|s| other.is_text_excluded(k, s))
                .cloned()
                .collect();
            if !kept.is_empty() {
                out.excluded_texts.insert(k.clone(), kept);
            }
        }

        // Bool equality.
        for (k, b) in &self.eq_bools {
            if other.eq_bools.get(k) == Some(b) {
                out.eq_bools.insert(k.clone(), *b);
            }
        }

        // Pairwise relations: join relations on identical (lhs, rhs) pairs.
        for r1 in &self.relations {
            for r2 in &other.relations {
                if r1.lhs == r2.lhs
                    && r1.rhs == r2.rhs
                    && let Some(joined_op) = r1.op.join(r2.op)
                    && !out.has_relation(&r1.lhs, joined_op, &r1.rhs)
                {
                    out.relations.push(PairwiseRel {
                        lhs: r1.lhs.clone(),
                        op: joined_op,
                        rhs: r1.rhs.clone(),
                    });
                }
            }
        }

        out
    }

    fn is_text_excluded(&self, var: &str, text: &str) -> bool {
        if let Some(eq) = self.eq_texts.get(var)
            && eq != text
        {
            return true;
        }
        self.excluded_texts
            .get(var)
            .is_some_and(|xs| xs.iter().any(|s| s == text))
    }

    /// Soundly evaluate the numeric interval of `expr` in `self`.
    pub fn eval_interval(&self, expr: &Expr, summaries: &HashMap<String, FnSummary>) -> Interval {
        match expr {
            Expr::Literal(Literal::Number(n)) => Interval::point(*n),
            Expr::Ref(name) => self.interval_of(name),
            Expr::UnaryOp {
                op: UnaryOp::Negate,
                operand,
            } => self.eval_interval(operand, summaries).neg(),
            Expr::BinOp { op, left, right } => {
                let l = self.eval_interval(left, summaries);
                let r = self.eval_interval(right, summaries);
                match op {
                    BinOp::Add => l.add(r),
                    BinOp::Subtract => l.sub(r),
                    BinOp::Multiply => {
                        let prod = l.mul(r);
                        if left == right {
                            if !l.contains(0.0) && !l.is_empty() {
                                prod.meet(Interval::positive())
                            } else {
                                prod.meet(Interval::non_negative())
                            }
                        } else {
                            prod
                        }
                    }
                    BinOp::Divide => l.div(r),
                    _ => Interval::top(),
                }
            }
            Expr::Ok(inner) => self.eval_interval(inner, summaries),
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let t_env = self.narrow_expr(condition, true, summaries);
                let e_env = self.narrow_expr(condition, false, summaries);
                let iv_t = if t_env.unreachable {
                    Interval::empty()
                } else {
                    t_env.eval_interval(then_expr, summaries)
                };
                let iv_e = if e_env.unreachable {
                    Interval::empty()
                } else {
                    e_env.eval_interval(else_expr, summaries)
                };
                iv_t.join(iv_e)
            }
            Expr::Call { function, args, .. } => match (function.as_str(), args.as_slice()) {
                ("abs", [a]) => self.eval_interval(a, summaries).abs(),
                ("min", [a, b]) => self
                    .eval_interval(a, summaries)
                    .min(self.eval_interval(b, summaries)),
                ("max", [a, b]) => self
                    .eval_interval(a, summaries)
                    .max(self.eval_interval(b, summaries)),
                ("clamp", [x, lo, hi]) => self.eval_interval(x, summaries).clamp(
                    self.eval_interval(lo, summaries),
                    self.eval_interval(hi, summaries),
                ),
                ("len" | "fsize" | "ct", _) => Interval::non_negative(),
                ("sqrt", [a]) => self.eval_interval(a, summaries).sqrt(),
                ("exp", [_]) => Interval::positive(),
                ("flr", [a]) => self.eval_interval(a, summaries).floor(),
                ("cel", [a]) => self.eval_interval(a, summaries).ceil(),
                ("rou", [a]) => self.eval_interval(a, summaries).round(),
                _ => {
                    // Use callee's `ens` postcondition summary if available.
                    if let Some(summary) = summaries.get(function)
                        && let Some(ens) = &summary.postcondition
                    {
                        return self.eval_postcondition_interval(summary, args, ens, summaries);
                    }
                    Interval::top()
                }
            },
            _ => Interval::top(),
        }
    }

    /// Derive the return interval promised by a callee's `ens` postcondition.
    fn eval_postcondition_interval(
        &self,
        summary: &FnSummary,
        args: &[Expr],
        ens: &Expr,
        summaries: &HashMap<String, FnSummary>,
    ) -> Interval {
        let mut subst = HashMap::new();
        for (pname, arg) in summary.params.iter().zip(args.iter()) {
            subst.insert(pname.clone(), arg.clone());
        }
        // Map both `result` and `ret` to a fresh synthetic variable name.
        let ret_var = "__call_ret__";
        subst.insert("result".to_string(), Expr::Ref(ret_var.to_string()));
        subst.insert("ret".to_string(), Expr::Ref(ret_var.to_string()));
        let instantiated = substitute_expr(ens, &subst);
        let narrowed = self.narrow_expr(&instantiated, true, summaries);
        narrowed.interval_of(ret_var)
    }

    /// Narrow `self` assuming `expr` evaluates to `truth`.
    pub fn narrow_expr(
        &self,
        expr: &Expr,
        truth: bool,
        summaries: &HashMap<String, FnSummary>,
    ) -> Self {
        if self.unreachable {
            return self.clone();
        }
        match expr {
            Expr::UnaryOp {
                op: UnaryOp::Not,
                operand,
            } => self.narrow_expr(operand, !truth, summaries),
            Expr::Literal(Literal::Bool(b)) => {
                let mut out = self.clone();
                if *b != truth {
                    out.unreachable = true;
                }
                out
            }
            Expr::Ref(name) => {
                let mut out = self.clone();
                if let Some(&prev) = out.eq_bools.get(name)
                    && prev != truth
                {
                    out.unreachable = true;
                } else {
                    out.eq_bools.insert(name.clone(), truth);
                }
                out
            }
            Expr::BinOp {
                op: BinOp::And,
                left,
                right,
            } => {
                if truth {
                    self.narrow_expr(left, true, summaries)
                        .narrow_expr(right, true, summaries)
                } else {
                    self.narrow_expr(left, false, summaries)
                        .join(&self.narrow_expr(right, false, summaries))
                }
            }
            Expr::BinOp {
                op: BinOp::Or,
                left,
                right,
            } => {
                if truth {
                    self.narrow_expr(left, true, summaries)
                        .join(&self.narrow_expr(right, true, summaries))
                } else {
                    self.narrow_expr(left, false, summaries)
                        .narrow_expr(right, false, summaries)
                }
            }
            Expr::BinOp { op, left, right } => {
                let Some(rel) = RelOp::from_binop(op) else {
                    return self.clone();
                };
                let eff = if truth { rel } else { rel.negate() };
                let mut out = self.clone();
                out.narrow_comparison(left, eff, right, summaries);
                out
            }
            _ => self.clone(),
        }
    }

    fn narrow_comparison(
        &mut self,
        left: &Expr,
        op: RelOp,
        right: &Expr,
        summaries: &HashMap<String, FnSummary>,
    ) {
        // Variable vs variable relation.
        if let (Expr::Ref(lv), Expr::Ref(rv)) = (left, right) {
            self.add_relation(lv, op, rv);
            return;
        }
        // Normalize so variable (or affine expression) is on the left.
        if let Expr::Ref(v) = left {
            self.narrow_var_against_expr(v, op, right, summaries);
            return;
        }
        if let Expr::Ref(v) = right {
            self.narrow_var_against_expr(v, op.flip(), left, summaries);
            return;
        }
        // Handle simple affine expressions like `(+x 1) > 0` -> `x > -1`.
        if let Some((v, off)) = extract_affine_var(left)
            && let Some(c) = self.eval_interval(right, summaries).as_point()
        {
            self.narrow_var_against_interval(&v, op, Interval::point(c - off));
            return;
        }
        if let Some((v, off)) = extract_affine_var(right)
            && let Some(c) = self.eval_interval(left, summaries).as_point()
        {
            self.narrow_var_against_interval(&v, op.flip(), Interval::point(c - off));
            return;
        }
        // Pure constant check: detect unreachable branch (e.g. `= 1 2`).
        let iv_l = self.eval_interval(left, summaries);
        let iv_r = self.eval_interval(right, summaries);
        if Interval::prove_rel(iv_l, op, iv_r) == Some(false) {
            self.unreachable = true;
        }
    }

    fn narrow_var_against_expr(
        &mut self,
        var: &str,
        op: RelOp,
        rhs: &Expr,
        summaries: &HashMap<String, FnSummary>,
    ) {
        match rhs {
            Expr::Literal(Literal::Text(s)) => {
                match op {
                    RelOp::Eq => {
                        if self.is_text_excluded(var, s) {
                            self.unreachable = true;
                        } else {
                            self.eq_texts.insert(var.to_string(), s.clone());
                        }
                    }
                    RelOp::Ne => {
                        if self.eq_texts.get(var).is_some_and(|e| e == s) {
                            self.unreachable = true;
                        } else {
                            let list = self.excluded_texts.entry(var.to_string()).or_default();
                            if !list.contains(s) {
                                list.push(s.clone());
                            }
                        }
                    }
                    _ => {}
                }
                return;
            }
            Expr::Literal(Literal::Bool(b)) => {
                let target = match op {
                    RelOp::Eq => Some(*b),
                    RelOp::Ne => Some(!*b),
                    _ => None,
                };
                if let Some(tb) = target {
                    if self.eq_bools.get(var).is_some_and(|&prev| prev != tb) {
                        self.unreachable = true;
                    } else {
                        self.eq_bools.insert(var.to_string(), tb);
                    }
                }
                return;
            }
            _ => {}
        }

        let iv_rhs = self.eval_interval(rhs, summaries);
        self.narrow_var_against_interval(var, op, iv_rhs);
    }

    fn narrow_var_against_interval(&mut self, var: &str, op: RelOp, rhs: Interval) {
        let cur = self.interval_of(var);
        match op {
            RelOp::Ne => {
                if let Some(c) = rhs.as_point() {
                    self.exclude_num(var, c);
                }
            }
            RelOp::Eq => {
                self.set_interval(var, cur.meet(rhs));
            }
            RelOp::Lt => {
                if let Some(h) = rhs.hi {
                    let bound = Interval::from_bounds(None, false, Some(h), false);
                    self.set_interval(var, cur.meet(bound));
                }
            }
            RelOp::Le => {
                if let Some(h) = rhs.hi {
                    let bound = Interval::from_bounds(None, false, Some(h), rhs.hi_inclusive);
                    self.set_interval(var, cur.meet(bound));
                }
            }
            RelOp::Gt => {
                if let Some(l) = rhs.lo {
                    let bound = Interval::from_bounds(Some(l), false, None, false);
                    self.set_interval(var, cur.meet(bound));
                }
            }
            RelOp::Ge => {
                if let Some(l) = rhs.lo {
                    let bound = Interval::from_bounds(Some(l), rhs.lo_inclusive, None, false);
                    self.set_interval(var, cur.meet(bound));
                }
            }
        }
    }

    /// Attempt to statically prove `expr` holds in `self`.
    pub fn prove_expr(
        &self,
        expr: &Expr,
        summaries: &HashMap<String, FnSummary>,
    ) -> ProofOutcome {
        if self.unreachable {
            return ProofOutcome::proved("unreachable branch");
        }
        match expr {
            Expr::Literal(Literal::Bool(true)) => ProofOutcome::proved("constant true"),
            Expr::Literal(Literal::Bool(false)) => ProofOutcome::unproved("constant false"),
            Expr::Ref(name) => {
                if self.eq_bools.get(name) == Some(&true) {
                    ProofOutcome::proved(format!("guard establishes {name} = true"))
                } else {
                    ProofOutcome::unproved(format!("boolean '{name}' not statically known true"))
                }
            }
            Expr::UnaryOp {
                op: UnaryOp::Not,
                operand,
            } => self.prove_negated(operand, summaries),
            Expr::BinOp {
                op: BinOp::And,
                left,
                right,
            } => {
                let pl = self.prove_expr(left, summaries);
                if !pl.proved {
                    return pl;
                }
                let pr = self.prove_expr(right, summaries);
                if !pr.proved {
                    return pr;
                }
                ProofOutcome::proved(format!("{} & {}", pl.reason, pr.reason))
            }
            Expr::BinOp {
                op: BinOp::Or,
                left,
                right,
            } => {
                let pl = self.prove_expr(left, summaries);
                if pl.proved {
                    return pl;
                }
                let pr = self.prove_expr(right, summaries);
                if pr.proved {
                    return pr;
                }
                ProofOutcome::unproved(format!("neither branch proved: {}; {}", pl.reason, pr.reason))
            }
            Expr::BinOp { op, left, right } => {
                let Some(rel) = RelOp::from_binop(op) else {
                    return ProofOutcome::unproved(format!(
                        "unsupported predicate operator in {}",
                        format_contract_expr(expr)
                    ));
                };
                self.prove_comparison(left, rel, right, summaries)
            }
            _ => ProofOutcome::unproved(format!(
                "predicate {} is not statically decidable",
                format_contract_expr(expr)
            )),
        }
    }

    fn prove_negated(
        &self,
        expr: &Expr,
        summaries: &HashMap<String, FnSummary>,
    ) -> ProofOutcome {
        match expr {
            Expr::Literal(Literal::Bool(b)) => {
                if !*b {
                    ProofOutcome::proved("constant !false")
                } else {
                    ProofOutcome::unproved("constant !true")
                }
            }
            Expr::UnaryOp {
                op: UnaryOp::Not,
                operand,
            } => self.prove_expr(operand, summaries),
            Expr::Ref(name) => {
                if self.eq_bools.get(name) == Some(&false) {
                    ProofOutcome::proved(format!("guard establishes {name} = false"))
                } else {
                    ProofOutcome::unproved(format!("boolean '{name}' not statically known false"))
                }
            }
            Expr::BinOp {
                op: BinOp::And,
                left,
                right,
            } => {
                let pl = self.prove_negated(left, summaries);
                if pl.proved {
                    return pl;
                }
                self.prove_negated(right, summaries)
            }
            Expr::BinOp {
                op: BinOp::Or,
                left,
                right,
            } => {
                let pl = self.prove_negated(left, summaries);
                if !pl.proved {
                    return pl;
                }
                self.prove_negated(right, summaries)
            }
            Expr::BinOp { op, left, right } => {
                if let Some(rel) = RelOp::from_binop(op) {
                    self.prove_comparison(left, rel.negate(), right, summaries)
                } else {
                    ProofOutcome::unproved("negated predicate not statically decidable")
                }
            }
            _ => ProofOutcome::unproved("negated predicate not statically decidable"),
        }
    }

    fn prove_comparison(
        &self,
        left: &Expr,
        op: RelOp,
        right: &Expr,
        summaries: &HashMap<String, FnSummary>,
    ) -> ProofOutcome {
        // 1. Syntactic reflexivity for `=`, `<=`, `>=`.
        if left == right && matches!(op, RelOp::Eq | RelOp::Le | RelOp::Ge) {
            return ProofOutcome::proved(format!(
                "reflexive {}",
                op.symbol()
            ));
        }

        // 2. Numeric interval proof.
        let iv_l = self.eval_interval(left, summaries);
        let iv_r = self.eval_interval(right, summaries);
        if Interval::prove_rel(iv_l, op, iv_r) == Some(true) {
            return ProofOutcome::proved(format!(
                "intervals {iv_l} {} {iv_r}",
                op.symbol()
            ));
        }

        // 3. Excluded numeric constant proof (`x != c` from guard).
        if op == RelOp::Ne {
            if let Expr::Ref(v) = left
                && let Some(c) = iv_r.as_point()
                && self.is_num_excluded(v, c)
            {
                return ProofOutcome::proved(format!("guard establishes {v} != {c}"));
            }
            if let Expr::Ref(v) = right
                && let Some(c) = iv_l.as_point()
                && self.is_num_excluded(v, c)
            {
                return ProofOutcome::proved(format!("guard establishes {v} != {c}"));
            }
        }

        // 4. Pairwise variable relation proof.
        if let (Expr::Ref(lv), Expr::Ref(rv)) = (left, right)
            && self.has_relation(lv, op, rv)
        {
            return ProofOutcome::proved(format!("pairwise relation {lv} {} {rv}", op.symbol()));
        }

        // 5. Affine linear-offset proof (e.g. `(+x 1) > x`, `(+a 1) > b` when `a >= b`).
        if let (Some((vl, ol)), Some((vr, or_))) = (extract_affine_var(left), extract_affine_var(right)) {
            if vl == vr {
                if compare_f64(ol, op, or_) {
                    return ProofOutcome::proved(format!(
                        "affine offset {vl}+{ol} {} {vr}+{or_}",
                        op.symbol()
                    ));
                }
            } else if self.prove_affine_pair(&vl, ol, op, &vr, or_) {
                return ProofOutcome::proved(format!(
                    "pairwise linear inequality {vl}+{ol} {} {vr}+{or_}",
                    op.symbol()
                ));
            }
        }

        // 6. Text / Bool comparisons.
        match (left, right) {
            (Expr::Literal(Literal::Text(a)), Expr::Literal(Literal::Text(b))) => {
                if (op == RelOp::Eq && a == b) || (op == RelOp::Ne && a != b) {
                    return ProofOutcome::proved("constant text comparison");
                }
            }
            (Expr::Ref(v), Expr::Literal(Literal::Text(s))) => {
                if op == RelOp::Eq && self.eq_texts.get(v) == Some(s) {
                    return ProofOutcome::proved(format!("guard establishes {v} = \"{s}\""));
                }
                if op == RelOp::Ne && self.is_text_excluded(v, s) {
                    return ProofOutcome::proved(format!("guard establishes {v} != \"{s}\""));
                }
            }
            (Expr::Literal(Literal::Text(s)), Expr::Ref(v)) => {
                if op == RelOp::Eq && self.eq_texts.get(v) == Some(s) {
                    return ProofOutcome::proved(format!("guard establishes {v} = \"{s}\""));
                }
                if op == RelOp::Ne && self.is_text_excluded(v, s) {
                    return ProofOutcome::proved(format!("guard establishes {v} != \"{s}\""));
                }
            }
            (Expr::Literal(Literal::Bool(a)), Expr::Literal(Literal::Bool(b))) => {
                if (op == RelOp::Eq && a == b) || (op == RelOp::Ne && a != b) {
                    return ProofOutcome::proved("constant bool comparison");
                }
            }
            (Expr::Ref(v), Expr::Literal(Literal::Bool(b)))
            | (Expr::Literal(Literal::Bool(b)), Expr::Ref(v)) => {
                if let Some(&known) = self.eq_bools.get(v)
                    && ((op == RelOp::Eq && known == *b) || (op == RelOp::Ne && known != *b))
                {
                    return ProofOutcome::proved(format!("guard establishes {v} = {known}"));
                }
            }
            _ => {}
        }

        ProofOutcome::unproved(format!(
            "interval {iv_l} vs {iv_r} does not prove {} {} {}",
            format_contract_expr(left),
            op.symbol(),
            format_contract_expr(right)
        ))
    }

    fn prove_affine_pair(&self, vl: &str, ol: f64, op: RelOp, vr: &str, or_: f64) -> bool {
        if self.has_relation(vl, RelOp::Eq, vr) {
            return compare_f64(ol, op, or_);
        }
        match op {
            RelOp::Gt => {
                (self.has_relation(vl, RelOp::Gt, vr) && ol >= or_)
                    || (self.has_relation(vl, RelOp::Ge, vr) && ol > or_)
            }
            RelOp::Ge => self.has_relation(vl, RelOp::Ge, vr) && ol >= or_,
            RelOp::Lt => {
                (self.has_relation(vl, RelOp::Lt, vr) && ol <= or_)
                    || (self.has_relation(vl, RelOp::Le, vr) && ol < or_)
            }
            RelOp::Le => self.has_relation(vl, RelOp::Le, vr) && ol <= or_,
            RelOp::Ne => {
                (self.has_relation(vl, RelOp::Ne, vr) && ol == or_)
                    || self.prove_affine_pair(vl, ol, RelOp::Gt, vr, or_)
                    || self.prove_affine_pair(vl, ol, RelOp::Lt, vr, or_)
            }
            RelOp::Eq => false,
        }
    }
}

fn compare_f64(a: f64, op: RelOp, b: f64) -> bool {
    match op {
        RelOp::Lt => a < b,
        RelOp::Le => a <= b,
        RelOp::Eq => a == b,
        RelOp::Ne => a != b,
        RelOp::Ge => a >= b,
        RelOp::Gt => a > b,
    }
}

fn extract_var_offset(op: &BinOp, left: &Expr, right: &Expr) -> Option<(String, f64)> {
    match (op, left, right) {
        (BinOp::Add, Expr::Ref(v), Expr::Literal(Literal::Number(c))) => Some((v.clone(), *c)),
        (BinOp::Add, Expr::Literal(Literal::Number(c)), Expr::Ref(v)) => Some((v.clone(), *c)),
        (BinOp::Subtract, Expr::Ref(v), Expr::Literal(Literal::Number(c))) => Some((v.clone(), -*c)),
        _ => None,
    }
}

fn extract_affine_var(expr: &Expr) -> Option<(String, f64)> {
    match expr {
        Expr::Ref(v) => Some((v.clone(), 0.0)),
        Expr::BinOp { op, left, right } => extract_var_offset(op, left, right),
        _ => None,
    }
}

/// Substitute variable references in `expr` according to `env`.
pub fn substitute_expr(expr: &Expr, env: &HashMap<String, Expr>) -> Expr {
    match expr {
        Expr::Ref(name) => env.get(name).cloned().unwrap_or_else(|| expr.clone()),
        Expr::BinOp { op, left, right } => Expr::BinOp {
            op: op.clone(),
            left: Box::new(substitute_expr(left, env)),
            right: Box::new(substitute_expr(right, env)),
        },
        Expr::UnaryOp { op, operand } => Expr::UnaryOp {
            op: op.clone(),
            operand: Box::new(substitute_expr(operand, env)),
        },
        Expr::Call {
            function,
            args,
            unwrap,
        } => Expr::Call {
            function: function.clone(),
            args: args.iter().map(|a| substitute_expr(a, env)).collect(),
            unwrap: *unwrap,
        },
        Expr::Ok(inner) => Expr::Ok(Box::new(substitute_expr(inner, env))),
        Expr::Err(inner) => Expr::Err(Box::new(substitute_expr(inner, env))),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => Expr::Ternary {
            condition: Box::new(substitute_expr(condition, env)),
            then_expr: Box::new(substitute_expr(then_expr, env)),
            else_expr: Box::new(substitute_expr(else_expr, env)),
        },
        _ => expr.clone(),
    }
}

/// Format a contract expression for human-readable diagnostics & obligations.
pub fn format_contract_expr(expr: &Expr) -> String {
    match expr {
        Expr::Literal(Literal::Number(n)) => n.to_string(),
        Expr::Literal(Literal::Text(s)) => format!("\"{s}\""),
        Expr::Literal(Literal::Bool(b)) => b.to_string(),
        Expr::Literal(Literal::Nil) => "nil".to_string(),
        Expr::Ref(name) => name.clone(),
        Expr::BinOp { op, left, right } => {
            let l = format_contract_expr(left);
            let r = format_contract_expr(right);
            let sym = match op {
                BinOp::Equals => "=",
                BinOp::NotEquals => "!=",
                BinOp::GreaterThan => ">",
                BinOp::GreaterOrEqual => ">=",
                BinOp::LessThan => "<",
                BinOp::LessOrEqual => "<=",
                BinOp::Add => "+",
                BinOp::Subtract => "-",
                BinOp::Multiply => "*",
                BinOp::Divide => "/",
                BinOp::Append => "+=",
                BinOp::And => "&",
                BinOp::Or => "|",
            };
            format!("{l}{sym}{r}")
        }
        Expr::UnaryOp { op, operand } => {
            let sym = match op {
                UnaryOp::Not => "!",
                UnaryOp::Negate => "-",
            };
            format!("{sym}{}", format_contract_expr(operand))
        }
        Expr::Call { function, args, .. } => {
            if args.is_empty() {
                format!("{function}()")
            } else {
                let parts: Vec<String> = args.iter().map(format_contract_expr).collect();
                format!("({function} {})", parts.join(" "))
            }
        }
        _ => "?".to_string(),
    }
}

/// Normalize `ret` -> `result` so semantically identical `ens` clauses compare cleanly.
pub fn normalize_contract_expr(expr: &Expr) -> Expr {
    let mut map = HashMap::new();
    map.insert("ret".to_string(), Expr::Ref("result".to_string()));
    substitute_expr(expr, &map)
}

/// Check whether `premise` statically implies `conclusion` under the interval
/// and pairwise linear-inequality abstract domain.
///
/// Used by `ilo diff --base <rev>` (`ILO-D001`) to verify that a modified
/// `req` or `ens` contract is at least as strong as the base revision's
/// contract (`new_clause ==> base_clause`).
pub fn clause_implies(premise: &Expr, conclusion: &Expr) -> bool {
    let p = normalize_contract_expr(premise);
    let c = normalize_contract_expr(conclusion);
    if p == c {
        return true;
    }
    let empty_summaries = HashMap::new();
    let env = AbstractEnv::new().narrow_expr(&p, true, &empty_summaries);
    env.prove_expr(&c, &empty_summaries).proved
}

// ── Program Contract Analysis Pass ───────────────────────────────────────────

/// Run the interval + pairwise linear-inequality abstract interpreter over all
/// `req` preconditions and `ens` postconditions in `program`.
pub fn analyze_contracts(
    program: &Program,
    parse_failed_fns: &HashSet<String>,
) -> ContractAnalysis {
    let mut summaries: HashMap<String, FnSummary> = HashMap::new();
    for decl in &program.declarations {
        if let Decl::Function {
            name,
            params,
            precondition,
            postcondition,
            ..
        } = decl
        {
            if precondition.is_some() || postcondition.is_some() {
                summaries.insert(
                    name.clone(),
                    FnSummary {
                        params: params.iter().map(|p| p.name.clone()).collect(),
                        precondition: precondition.clone(),
                        postcondition: postcondition.clone(),
                    },
                );
            }
        }
    }

    if summaries.is_empty() {
        return ContractAnalysis::default();
    }

    let source_map = program.source.as_deref().map(SourceMap::new);
    let mut analyzer = ContractAnalyzer {
        summaries,
        source_map,
        obligations: Vec::new(),
        warnings: Vec::new(),
    };

    for decl in &program.declarations {
        if let Decl::Function {
            name,
            precondition,
            postcondition,
            body,
            ..
        } = decl
        {
            if parse_failed_fns.contains(name) {
                continue;
            }
            let mut env = AbstractEnv::new();
            // Seed function body with its own `req` precondition as an assumption.
            if let Some(req) = precondition {
                env = env.narrow_expr(req, true, &analyzer.summaries);
            }
            analyzer.analyze_stmts(name, body, postcondition.as_ref(), true, &mut env);
        }
    }

    ContractAnalysis {
        obligations: analyzer.obligations,
        warnings: analyzer.warnings,
    }
}

struct ContractAnalyzer {
    summaries: HashMap<String, FnSummary>,
    source_map: Option<SourceMap>,
    obligations: Vec<ContractObligation>,
    warnings: Vec<ContractWarning>,
}

impl ContractAnalyzer {
    fn line_of(&self, span: Span) -> usize {
        if span == Span::UNKNOWN {
            return 1;
        }
        self.source_map
            .as_ref()
            .map(|sm| sm.lookup(span.start).0)
            .unwrap_or(1)
    }

    /// Analyze a slice of statements, returning `true` if every execution path
    /// through `stmts` definitely exits the enclosing function.
    fn analyze_stmts(
        &mut self,
        func: &str,
        stmts: &[Spanned<Stmt>],
        postcond: Option<&Expr>,
        tail_is_return: bool,
        env: &mut AbstractEnv,
    ) -> bool {
        for (i, spanned) in stmts.iter().enumerate() {
            let is_tail = i + 1 == stmts.len();
            match &spanned.node {
                Stmt::Guard {
                    condition,
                    negated,
                    body: guard_body,
                    else_body,
                    braceless,
                } => {
                    // Check any `req`-gated calls inside the guard condition itself.
                    self.check_expr_preconditions(func, condition, spanned.span, env);

                    let cond_truth = !*negated;
                    let mut then_env = env.narrow_expr(condition, cond_truth, &self.summaries);
                    let mut else_env = env.narrow_expr(condition, !cond_truth, &self.summaries);

                    if *braceless {
                        // Braceless guard `cond expr`: `guard_body` ALWAYS early-returns.
                        self.analyze_stmts(func, guard_body, postcond, true, &mut then_env);
                        if let Some(eb) = else_body {
                            self.analyze_stmts(
                                func,
                                eb,
                                postcond,
                                tail_is_return && is_tail,
                                &mut else_env,
                            );
                        }
                        // Post-early-return fallthrough inherits negated condition!
                        *env = else_env;
                    } else if let Some(eb) = else_body {
                        // Braced `cond{then}{else}`: if at tail, both branches yield returns.
                        let branch_returns = tail_is_return && is_tail;
                        let then_ret = self.analyze_stmts(
                            func,
                            guard_body,
                            postcond,
                            branch_returns,
                            &mut then_env,
                        );
                        let else_ret = self.analyze_stmts(
                            func,
                            eb,
                            postcond,
                            branch_returns,
                            &mut else_env,
                        );
                        if branch_returns || (then_ret && else_ret) {
                            env.unreachable = true;
                            return true;
                        } else if then_ret {
                            *env = else_env;
                        } else if else_ret {
                            *env = then_env;
                        } else {
                            *env = then_env.join(&else_env);
                        }
                    } else {
                        // Braced one-armed guard `cond{body}` (no else).
                        let then_ret =
                            self.analyze_stmts(func, guard_body, postcond, false, &mut then_env);
                        if then_ret {
                            // `then` branch always returns -> fallthrough has `!cond`!
                            *env = else_env;
                        } else {
                            *env = then_env.join(&else_env);
                        }
                    }
                }
                Stmt::Let { name, value } => {
                    self.check_expr_preconditions(func, value, spanned.span, env);
                    env.assign_expr(name, value, &self.summaries);
                }
                Stmt::Destructure { bindings, value } => {
                    self.check_expr_preconditions(func, value, spanned.span, env);
                    for b in bindings {
                        env.invalidate(b);
                    }
                }
                Stmt::Return(expr) => {
                    self.check_expr_preconditions(func, expr, spanned.span, env);
                    if let Some(ens) = postcond {
                        self.check_postcond_expr(func, expr, spanned.span, ens, env);
                    }
                    env.unreachable = true;
                    return true;
                }
                Stmt::Expr(expr) => {
                    self.check_expr_preconditions(func, expr, spanned.span, env);
                    if tail_is_return && is_tail {
                        if let Some(ens) = postcond {
                            self.check_postcond_expr(func, expr, spanned.span, ens, env);
                        }
                        return true;
                    }
                }
                Stmt::Break(Some(expr)) => {
                    self.check_expr_preconditions(func, expr, spanned.span, env);
                }
                Stmt::Break(None) | Stmt::Continue => {}
                Stmt::Defer { expr, .. } => {
                    self.check_expr_preconditions(func, expr, spanned.span, env);
                }
                Stmt::Match { subject, arms } => {
                    if let Some(s) = subject {
                        self.check_expr_preconditions(func, s, spanned.span, env);
                    }
                    let arm_returns = tail_is_return && is_tail;
                    let mut joined: Option<AbstractEnv> = None;
                    let mut all_return = !arms.is_empty();
                    for arm in arms {
                        let mut arm_env = env.clone();
                        narrow_for_pattern(
                            &mut arm_env,
                            subject.as_ref(),
                            &arm.pattern,
                            &self.summaries,
                        );
                        let ret = self.analyze_stmts(
                            func,
                            &arm.body,
                            postcond,
                            arm_returns,
                            &mut arm_env,
                        );
                        if !ret {
                            all_return = false;
                            joined = Some(match joined {
                                None => arm_env,
                                Some(prev) => prev.join(&arm_env),
                            });
                        }
                    }
                    if arm_returns || all_return {
                        env.unreachable = true;
                        return true;
                    }
                    if let Some(j) = joined {
                        *env = j;
                    }
                }
                Stmt::ForEach {
                    binding,
                    collection,
                    body,
                } => {
                    self.check_expr_preconditions(func, collection, spanned.span, env);
                    let mut mutated = HashSet::new();
                    collect_assigned_vars(body, &mut mutated);
                    mutated.insert(binding.clone());
                    for v in &mutated {
                        env.invalidate(v);
                    }
                    let mut loop_env = env.clone();
                    self.analyze_stmts(func, body, postcond, false, &mut loop_env);
                    for v in &mutated {
                        env.invalidate(v);
                    }
                }
                Stmt::ForRange {
                    binding,
                    start,
                    end,
                    step,
                    body,
                } => {
                    self.check_expr_preconditions(func, start, spanned.span, env);
                    self.check_expr_preconditions(func, end, spanned.span, env);
                    if let Some(st) = step {
                        self.check_expr_preconditions(func, st, spanned.span, env);
                    }
                    let iv_start = env.eval_interval(start, &self.summaries);
                    let iv_end = env.eval_interval(end, &self.summaries);
                    let positive_step = match step {
                        None => true,
                        Some(st) => env
                            .eval_interval(st, &self.summaries)
                            .is_strictly_positive(),
                    };

                    let mut mutated = HashSet::new();
                    collect_assigned_vars(body, &mut mutated);
                    mutated.insert(binding.clone());
                    for v in &mutated {
                        env.invalidate(v);
                    }

                    let mut loop_env = env.clone();
                    if positive_step {
                        let range_iv = Interval::from_bounds(
                            iv_start.lo,
                            iv_start.lo_inclusive,
                            iv_end.hi,
                            false,
                        );
                        if !range_iv.is_empty() && !range_iv.is_top() {
                            loop_env.set_interval(binding, range_iv);
                        }
                    }
                    self.analyze_stmts(func, body, postcond, false, &mut loop_env);
                    for v in &mutated {
                        env.invalidate(v);
                    }
                }
                Stmt::While { condition, body } => {
                    let mut mutated = HashSet::new();
                    collect_assigned_vars(body, &mut mutated);
                    for v in &mutated {
                        env.invalidate(v);
                    }
                    self.check_expr_preconditions(func, condition, spanned.span, env);
                    let mut loop_env = env.narrow_expr(condition, true, &self.summaries);
                    self.analyze_stmts(func, body, postcond, false, &mut loop_env);
                    for v in &mutated {
                        env.invalidate(v);
                    }
                    // On normal loop exit (without break), condition became false.
                    if !stmts_contain_break(body) {
                        *env = env.narrow_expr(condition, false, &self.summaries);
                    }
                }
            }
        }
        false
    }

    fn check_postcond_expr(
        &mut self,
        func: &str,
        ret_expr: &Expr,
        span: Span,
        postcond: &Expr,
        env: &AbstractEnv,
    ) {
        // Error returns (`^e`) bypass postconditions on Ok results.
        if matches!(ret_expr, Expr::Err(_)) {
            return;
        }
        let inner = match ret_expr {
            Expr::Ok(e) => e.as_ref(),
            other => other,
        };

        // Evaluate in a copy of `env` where synthetic `__ret` is assigned `inner`
        // AND also try direct substitution of `result`/`ret` -> `inner` so both
        // interval properties and relational/affine expressions prove cleanly.
        let mut subst = HashMap::new();
        subst.insert("result".to_string(), inner.clone());
        subst.insert("ret".to_string(), inner.clone());
        let direct = substitute_expr(postcond, &subst);
        let mut outcome = env.prove_expr(&direct, &self.summaries);

        if !outcome.proved {
            let mut ret_env = env.clone();
            ret_env.assign_expr("__ret__", inner, &self.summaries);
            let mut sym_subst = HashMap::new();
            sym_subst.insert("result".to_string(), Expr::Ref("__ret__".to_string()));
            sym_subst.insert("ret".to_string(), Expr::Ref("__ret__".to_string()));
            let via_sym = substitute_expr(postcond, &sym_subst);
            let sym_outcome = ret_env.prove_expr(&via_sym, &self.summaries);
            if sym_outcome.proved {
                outcome = sym_outcome;
            }
        }

        let post_str = format_contract_expr(postcond);
        let line = self.line_of(span);
        let status = if outcome.proved {
            "proved"
        } else {
            "runtime-checked"
        };

        self.obligations.push(ContractObligation {
            function: func.to_string(),
            kind: "ens".to_string(),
            target: None,
            expr: post_str.clone(),
            status: status.to_string(),
            reason: outcome.reason.clone(),
            line,
        });

        if !outcome.proved {
            self.warnings.push(ContractWarning {
                function: func.to_string(),
                message: format!("return value may violate postcondition {post_str}"),
                hint: format!(
                    "ensure the returned value satisfies `ens {post_str}` (e.g. clamp/abs or guard before returning)"
                ),
                span,
            });
        }
    }

    fn check_expr_preconditions(
        &mut self,
        caller: &str,
        expr: &Expr,
        span: Span,
        env: &AbstractEnv,
    ) {
        match expr {
            Expr::Call { function, args, .. } => {
                // First check nested argument expressions.
                for arg in args {
                    self.check_expr_preconditions(caller, arg, span, env);
                }
                if let Some(summary) = self.summaries.get(function).cloned()
                    && let Some(precond) = &summary.precondition
                {
                    let mut subst = HashMap::new();
                    for (pname, arg) in summary.params.iter().zip(args.iter()) {
                        subst.insert(pname.clone(), arg.clone());
                    }
                    let effective = substitute_expr(precond, &subst);
                    let outcome = env.prove_expr(&effective, &self.summaries);
                    let precond_str = format_contract_expr(precond);
                    let line = self.line_of(span);
                    let status = if outcome.proved {
                        "proved"
                    } else {
                        "runtime-checked"
                    };

                    self.obligations.push(ContractObligation {
                        function: caller.to_string(),
                        kind: "req".to_string(),
                        target: Some(function.clone()),
                        expr: precond_str.clone(),
                        status: status.to_string(),
                        reason: outcome.reason.clone(),
                        line,
                    });

                    if !outcome.proved {
                        self.warnings.push(ContractWarning {
                            function: caller.to_string(),
                            message: format!(
                                "call to '{function}' may violate precondition {precond_str} — add a guard"
                            ),
                            hint: "guard before the call: negate the condition (e.g. for req b!=0, add `=b 0 ^\"...\"` before the call) or pass a statically valid literal".to_string(),
                            span,
                        });
                    }
                }
            }
            Expr::BinOp { left, right, .. } => {
                self.check_expr_preconditions(caller, left, span, env);
                self.check_expr_preconditions(caller, right, span, env);
            }
            Expr::UnaryOp { operand, .. }
            | Expr::Ok(operand)
            | Expr::Err(operand)
            | Expr::Todo(operand)
            | Expr::Panic(operand)
            | Expr::Field {
                object: operand, ..
            }
            | Expr::Index {
                object: operand, ..
            } => {
                self.check_expr_preconditions(caller, operand, span, env);
            }
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                self.check_expr_preconditions(caller, condition, span, env);
                let then_env = env.narrow_expr(condition, true, &self.summaries);
                let else_env = env.narrow_expr(condition, false, &self.summaries);
                self.check_expr_preconditions(caller, then_expr, span, &then_env);
                self.check_expr_preconditions(caller, else_expr, span, &else_env);
            }
            Expr::List(items) => {
                for item in items {
                    self.check_expr_preconditions(caller, item, span, env);
                }
            }
            Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
                for (_, val) in fields {
                    self.check_expr_preconditions(caller, val, span, env);
                }
            }
            Expr::With { object, updates } => {
                self.check_expr_preconditions(caller, object, span, env);
                for (_, val) in updates {
                    self.check_expr_preconditions(caller, val, span, env);
                }
            }
            Expr::NilCoalesce { value, default } => {
                self.check_expr_preconditions(caller, value, span, env);
                self.check_expr_preconditions(caller, default, span, env);
            }
            Expr::Match { subject, arms } => {
                if let Some(s) = subject {
                    self.check_expr_preconditions(caller, s, span, env);
                }
                for arm in arms {
                    let mut arm_env = env.clone();
                    narrow_for_pattern(
                        &mut arm_env,
                        subject.as_deref(),
                        &arm.pattern,
                        &self.summaries,
                    );
                    self.analyze_stmts(caller, &arm.body, None, false, &mut arm_env);
                }
            }
            Expr::MakeClosure { captures, .. } => {
                for c in captures {
                    self.check_expr_preconditions(caller, c, span, env);
                }
            }
            Expr::Literal(_) | Expr::Ref(_) => {}
        }
    }
}

fn narrow_for_pattern(
    env: &mut AbstractEnv,
    subject: Option<&Expr>,
    pattern: &Pattern,
    summaries: &HashMap<String, FnSummary>,
) {
    match pattern {
        Pattern::Literal(lit) => {
            if let Some(Expr::Ref(var)) = subject {
                match lit {
                    Literal::Number(n) => env.set_interval(var, Interval::point(*n)),
                    Literal::Text(s) => {
                        env.eq_texts.insert(var.clone(), s.clone());
                    }
                    Literal::Bool(b) => {
                        env.eq_bools.insert(var.clone(), *b);
                    }
                    Literal::Nil => {}
                }
            }
        }
        Pattern::Ok(binding) => {
            if let Some(subj) = subject {
                let iv = env.eval_interval(subj, summaries);
                env.invalidate(binding);
                if !iv.is_top() {
                    env.set_interval(binding, iv);
                }
            } else {
                env.invalidate(binding);
            }
        }
        Pattern::Err(binding)
        | Pattern::TypeIs { binding, .. }
        | Pattern::Variant {
            binding: Some(binding),
            ..
        } => {
            env.invalidate(binding);
        }
        Pattern::Wildcard | Pattern::Variant { binding: None, .. } | Pattern::Or(_) => {}
    }
}

fn collect_assigned_vars(stmts: &[Spanned<Stmt>], out: &mut HashSet<String>) {
    for s in stmts {
        match &s.node {
            Stmt::Let { name, .. } => {
                out.insert(name.clone());
            }
            Stmt::Destructure { bindings, .. } => {
                for b in bindings {
                    out.insert(b.clone());
                }
            }
            Stmt::Guard {
                body, else_body, ..
            } => {
                collect_assigned_vars(body, out);
                if let Some(eb) = else_body {
                    collect_assigned_vars(eb, out);
                }
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    collect_assigned_vars(&arm.body, out);
                }
            }
            Stmt::ForEach { binding, body, .. } | Stmt::ForRange { binding, body, .. } => {
                out.insert(binding.clone());
                collect_assigned_vars(body, out);
            }
            Stmt::While { body, .. } => {
                collect_assigned_vars(body, out);
            }
            _ => {}
        }
    }
}

fn stmts_contain_break(stmts: &[Spanned<Stmt>]) -> bool {
    for s in stmts {
        match &s.node {
            Stmt::Break(_) => return true,
            Stmt::Guard {
                body, else_body, ..
            } => {
                if stmts_contain_break(body)
                    || else_body.as_deref().is_some_and(stmts_contain_break)
                {
                    return true;
                }
            }
            Stmt::Match { arms, .. } => {
                if arms.iter().any(|a| stmts_contain_break(&a.body)) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_arithmetic_soundness() {
        let a = Interval::from_bounds(Some(2.0), true, Some(5.0), true);
        let b = Interval::from_bounds(Some(1.0), false, Some(4.0), true);
        let sum = a.add(b);
        assert_eq!(sum.lo, Some(3.0));
        assert!(!sum.lo_inclusive);
        assert_eq!(sum.hi, Some(9.0));
        assert!(sum.hi_inclusive);

        let diff = a.sub(b);
        assert_eq!(diff.lo, Some(-2.0));
        assert!(diff.lo_inclusive);
        assert_eq!(diff.hi, Some(4.0));
        assert!(!diff.hi_inclusive);

        let prod = a.mul(b);
        assert_eq!(prod.lo, Some(2.0));
        assert!(!prod.lo_inclusive);
        assert_eq!(prod.hi, Some(20.0));
        assert!(prod.hi_inclusive);

        let quot = a.div(b);
        assert_eq!(quot.lo, Some(0.5));
        assert!(quot.lo_inclusive);
        assert_eq!(quot.hi, Some(5.0));
        assert!(!quot.hi_inclusive);
    }

    #[test]
    fn interval_abs_min_max_clamp() {
        let neg_to_pos = Interval::from_bounds(Some(-3.0), true, Some(2.0), false);
        let ab = neg_to_pos.abs();
        assert_eq!(ab.lo, Some(0.0));
        assert!(ab.lo_inclusive);
        assert_eq!(ab.hi, Some(3.0));
        assert!(ab.hi_inclusive);

        let c = Interval::top().clamp(Interval::point(0.0), Interval::point(100.0));
        assert_eq!(c.lo, Some(0.0));
        assert_eq!(c.hi, Some(100.0));
        assert!(c.lo_inclusive && c.hi_inclusive);
    }

    #[test]
    fn pairwise_transitivity_and_invalidation() {
        let mut env = AbstractEnv::new();
        env.add_relation("a", RelOp::Lt, "b");
        env.add_relation("b", RelOp::Le, "c");
        assert!(env.has_relation("a", RelOp::Lt, "c"));
        assert!(env.has_relation("c", RelOp::Gt, "a"));
        assert!(env.has_relation("a", RelOp::Ne, "c"));

        // Reassignment invalidates stale pairwise relations.
        env.invalidate("b");
        assert!(!env.has_relation("a", RelOp::Lt, "b"));
        // Relation `a < c` that no longer depends on `b` remains valid!
        assert!(env.has_relation("a", RelOp::Lt, "c"));
        env.invalidate("a");
        assert!(!env.has_relation("a", RelOp::Lt, "c"));
    }

    #[test]
    fn clause_implication_checks_weakening() {
        let gt0 = Expr::BinOp {
            op: BinOp::GreaterThan,
            left: Box::new(Expr::Ref("ret".into())),
            right: Box::new(Expr::Literal(Literal::Number(0.0))),
        };
        let ge0 = Expr::BinOp {
            op: BinOp::GreaterOrEqual,
            left: Box::new(Expr::Ref("result".into())),
            right: Box::new(Expr::Literal(Literal::Number(0.0))),
        };
        assert!(clause_implies(&gt0, &ge0)); // strengthening: >0 => >=0
        assert!(!clause_implies(&ge0, &gt0)); // weakening: >=0 =/=> >0
    }
}
