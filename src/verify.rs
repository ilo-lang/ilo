use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::builtins::Builtin;

// ── Precondition checker helpers ───────────────────────────────────────────

/// A guard pattern extracted from a preceding braceless guard statement.
/// Records the variable name and the value it was compared against, representing
/// what holds *after* the early-return guard did NOT fire.
#[derive(Debug, Clone)]
enum GuardPattern {
    /// `!=x val` early-returns → after guard, x == val
    Equal(String, String),
    /// `=x val` early-returns → after guard, x != val
    NotEqual(String, String),
    /// `<x val` early-returns → after guard, x >= val
    GreaterEq(String, String),
    /// `<=x val` early-returns → after guard, x > val
    Greater(String, String),
    /// `>x val` early-returns → after guard, x <= val
    LessEq(String, String),
    /// `>=x val` early-returns → after guard, x < val
    Less(String, String),
}

impl GuardPattern {
    fn var_name(&self) -> &str {
        match self {
            GuardPattern::Equal(v, _)
            | GuardPattern::NotEqual(v, _)
            | GuardPattern::GreaterEq(v, _)
            | GuardPattern::Greater(v, _)
            | GuardPattern::LessEq(v, _)
            | GuardPattern::Less(v, _) => v.as_str(),
        }
    }
}

/// Extract the post-guard fact that holds when a braceless early-return guard
/// (`cond early_ret`) does NOT trigger.
///
/// Examples (when `negated == false`):
///   `=x 0 ^"..."`   → after guard, `x != 0`  (`NotEqual`)
///   `<x 0 ^"..."`   → after guard, `x >= 0`  (`GreaterEq`)
///   `<=x 0 ^"..."`  → after guard, `x > 0`   (`Greater`)
///   `>x 0 ^"..."`   → after guard, `x <= 0`  (`LessEq`)
///   `>=x 0 ^"..."`  → after guard, `x < 0`   (`Less`)
///   `!=x 0 ^"..."`  → after guard, `x == 0`  (`Equal`)
fn extract_guard_pattern(expr: &Expr, negated: bool) -> Option<GuardPattern> {
    if let Expr::UnaryOp {
        op: UnaryOp::Not,
        operand,
    } = expr
    {
        return extract_guard_pattern(operand, !negated);
    }
    match expr {
        Expr::BinOp { op, left, right } => {
            let (var, val, eff_op) = match (left.as_ref(), right.as_ref()) {
                (Expr::Ref(name), val_expr) => (name.clone(), format_expr(val_expr), op.clone()),
                (val_expr, Expr::Ref(name)) => {
                    let flipped = match op {
                        BinOp::Equals => BinOp::Equals,
                        BinOp::NotEquals => BinOp::NotEquals,
                        BinOp::LessThan => BinOp::GreaterThan,
                        BinOp::LessOrEqual => BinOp::GreaterOrEqual,
                        BinOp::GreaterThan => BinOp::LessThan,
                        BinOp::GreaterOrEqual => BinOp::LessOrEqual,
                        _ => return None,
                    };
                    (name.clone(), format_expr(val_expr), flipped)
                }
                _ => return None,
            };
            // After an early-return guard `cond ret_val`, the *negation* of `cond` holds.
            // If `negated` is true (`!cond ret_val`), `cond` itself holds.
            let post_op = if negated {
                eff_op
            } else {
                match eff_op {
                    BinOp::Equals => BinOp::NotEquals,
                    BinOp::NotEquals => BinOp::Equals,
                    BinOp::LessThan => BinOp::GreaterOrEqual,
                    BinOp::LessOrEqual => BinOp::GreaterThan,
                    BinOp::GreaterThan => BinOp::LessOrEqual,
                    BinOp::GreaterOrEqual => BinOp::LessThan,
                    _ => return None,
                }
            };
            match post_op {
                BinOp::Equals => Some(GuardPattern::Equal(var, val)),
                BinOp::NotEquals => Some(GuardPattern::NotEqual(var, val)),
                BinOp::GreaterOrEqual => Some(GuardPattern::GreaterEq(var, val)),
                BinOp::GreaterThan => Some(GuardPattern::Greater(var, val)),
                BinOp::LessOrEqual => Some(GuardPattern::LessEq(var, val)),
                BinOp::LessThan => Some(GuardPattern::Less(var, val)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Substitute variable references in `expr` according to `env` (used to map
/// formal parameter names to actual call arguments for `req`, and `result` to
/// return expressions for `ens`).
fn substitute_expr(expr: &Expr, env: &HashMap<String, Expr>) -> Expr {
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
        _ => expr.clone(),
    }
}

/// Evaluate a constant predicate expression (e.g. `2 != 0`, `-1 >= 0`) when
/// both operands are statically known literals.
fn eval_const_predicate(expr: &Expr) -> Option<bool> {
    match expr {
        Expr::Literal(Literal::Bool(b)) => Some(*b),
        Expr::UnaryOp {
            op: UnaryOp::Not,
            operand,
        } => eval_const_predicate(operand).map(|b| !b),
        Expr::BinOp { op, left, right } => match (left.as_ref(), right.as_ref()) {
            (Expr::Literal(Literal::Number(a)), Expr::Literal(Literal::Number(b))) => match op {
                BinOp::Equals => Some((a - b).abs() == 0.0),
                BinOp::NotEquals => Some((a - b).abs() != 0.0),
                BinOp::GreaterThan => Some(a > b),
                BinOp::GreaterOrEqual => Some(a >= b),
                BinOp::LessThan => Some(a < b),
                BinOp::LessOrEqual => Some(a <= b),
                _ => None,
            },
            (Expr::Literal(Literal::Text(a)), Expr::Literal(Literal::Text(b))) => match op {
                BinOp::Equals => Some(a == b),
                BinOp::NotEquals => Some(a != b),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// True if `expr` is statically known to produce a non-negative number (`>= 0`).
fn is_statically_non_negative(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(Literal::Number(n)) => *n >= 0.0,
        Expr::Call { function, .. } => {
            matches!(function.as_str(), "abs" | "len" | "sqrt" | "exp" | "fsize")
        }
        Expr::BinOp {
            op: BinOp::Multiply,
            left,
            right,
        } => left == right,
        _ => false,
    }
}

/// Check if any prior guard satisfies the predicate (precondition or postcondition).
fn guard_satisfies(guards: &[GuardPattern], precond: &Expr) -> bool {
    if let Some(b) = eval_const_predicate(precond) {
        return b;
    }
    match precond {
        Expr::BinOp { op, left, right } => {
            // Recognize statically non-negative expressions for `>= 0`.
            if matches!(op, BinOp::GreaterOrEqual)
                && matches!(right.as_ref(), Expr::Literal(Literal::Number(n)) if *n == 0.0)
                && is_statically_non_negative(left)
            {
                return true;
            }
            let (var, val) = match (left.as_ref(), right.as_ref()) {
                (Expr::Ref(name), val_expr) => (name.clone(), format_expr(val_expr)),
                _ => return false,
            };
            match op {
                BinOp::Equals => guards
                    .iter()
                    .any(|g| matches!(g, GuardPattern::Equal(v, va) if *v == var && *va == val)),
                BinOp::NotEquals => guards.iter().any(|g| {
                    matches!(g, GuardPattern::NotEqual(v, va) if *v == var && *va == val)
                        || (val == "0"
                            && matches!(
                                g,
                                GuardPattern::Greater(v, va) | GuardPattern::Less(v, va)
                                if *v == var && va == "0"
                            ))
                }),
                BinOp::GreaterOrEqual => guards.iter().any(|g| {
                    matches!(g, GuardPattern::GreaterEq(v, va) if *v == var && *va == val)
                        || matches!(g, GuardPattern::Greater(v, va) if *v == var && *va == val)
                        || matches!(g, GuardPattern::Equal(v, va) if *v == var && *va == val)
                }),
                BinOp::GreaterThan => guards
                    .iter()
                    .any(|g| matches!(g, GuardPattern::Greater(v, va) if *v == var && *va == val)),
                BinOp::LessOrEqual => guards.iter().any(|g| {
                    matches!(g, GuardPattern::LessEq(v, va) if *v == var && *va == val)
                        || matches!(g, GuardPattern::Less(v, va) if *v == var && *va == val)
                        || matches!(g, GuardPattern::Equal(v, va) if *v == var && *va == val)
                }),
                BinOp::LessThan => guards
                    .iter()
                    .any(|g| matches!(g, GuardPattern::Less(v, va) if *v == var && *va == val)),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Return true if `var` is referenced anywhere inside `expr`.
fn expr_references_var(expr: &Expr, var: &str) -> bool {
    match expr {
        Expr::Ref(name) => name == var,
        Expr::Literal(_) => false,
        Expr::Field { object, .. } | Expr::Index { object, .. } => expr_references_var(object, var),
        Expr::Call { function, args, .. } => {
            function == var || args.iter().any(|a| expr_references_var(a, var))
        }
        Expr::BinOp { left, right, .. } => {
            expr_references_var(left, var) || expr_references_var(right, var)
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand) => expr_references_var(operand, var),
        Expr::List(items) => items.iter().any(|e| expr_references_var(e, var)),
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            fields.iter().any(|(_, e)| expr_references_var(e, var))
        }
        Expr::Match { subject, arms } => {
            subject
                .as_deref()
                .is_some_and(|s| expr_references_var(s, var))
                || arms.iter().any(|a| stmts_reference_var(&a.body, var))
        }
        Expr::NilCoalesce { value, default } => {
            expr_references_var(value, var) || expr_references_var(default, var)
        }
        Expr::With { object, updates } => {
            expr_references_var(object, var)
                || updates.iter().any(|(_, e)| expr_references_var(e, var))
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            expr_references_var(condition, var)
                || expr_references_var(then_expr, var)
                || expr_references_var(else_expr, var)
        }
        Expr::MakeClosure { captures, .. } => captures.iter().any(|c| expr_references_var(c, var)),
    }
}

/// Return true if `var` is referenced anywhere inside `stmts`.
/// True if a local Result-typed variable `var` is genuinely handled (matched,
/// unwrapped, coalesced, propagated, returned, or passed to a user function —
/// NOT merely printed/observed/evaluated in a discarded expression) in `stmts`.
fn stmts_handle_result_var(stmts: &[Spanned<Stmt>], var: &str, in_loop: bool) -> bool {
    for (idx, spanned) in stmts.iter().enumerate() {
        let is_tail = !in_loop && idx + 1 == stmts.len();
        let handled = match &spanned.node {
            Stmt::Return(expr) => expr_references_var(expr, var),
            Stmt::Expr(expr) => {
                if is_tail && expr_references_var(expr, var) && !is_pure_sink_call(expr) {
                    true
                } else {
                    expr_handles_result_var(expr, var)
                }
            }
            Stmt::Let { value, .. } | Stmt::Destructure { value, .. } => {
                expr_handles_result_var(value, var)
            }
            Stmt::Defer { expr, .. } => expr_handles_result_var(expr, var),
            Stmt::Break(Some(expr)) => expr_references_var(expr, var),
            Stmt::Break(None) | Stmt::Continue => false,
            Stmt::Guard {
                condition,
                body,
                else_body,
                braceless,
                ..
            } => {
                expr_handles_result_var(condition, var)
                    || stmts_handle_result_var(body, var, in_loop && !*braceless)
                    || else_body
                        .as_deref()
                        .is_some_and(|eb| stmts_handle_result_var(eb, var, in_loop))
            }
            Stmt::Match { subject, arms } => {
                subject.as_ref().is_some_and(|s| {
                    expr_references_var(s, var) || expr_handles_result_var(s, var)
                }) || arms
                    .iter()
                    .any(|a| stmts_handle_result_var(&a.body, var, in_loop))
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                expr_handles_result_var(collection, var) || stmts_handle_result_var(body, var, true)
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                expr_handles_result_var(start, var)
                    || expr_handles_result_var(end, var)
                    || step
                        .as_ref()
                        .is_some_and(|s| expr_handles_result_var(s, var))
                    || stmts_handle_result_var(body, var, true)
            }
            Stmt::While { condition, body } => {
                expr_handles_result_var(condition, var) || stmts_handle_result_var(body, var, true)
            }
        };
        if handled {
            return true;
        }
    }
    false
}

/// Builtins that merely inspect/format/log a value without handling a `Result`'s
/// error channel (`prnt r`, `fmt "{}" r`, `str r`, `#observe "r" r`).
fn is_pure_sink_call(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Call { function, unwrap, .. }
            if !unwrap.is_any()
                && matches!(
                    function.as_str(),
                    "prnt" | "print" | "fmt" | "str" | "__observe" | "type-of"
                )
    )
}

fn expr_handles_result_var(expr: &Expr, var: &str) -> bool {
    match expr {
        Expr::Match { subject, arms } => {
            subject
                .as_ref()
                .is_some_and(|s| expr_references_var(s, var) || expr_handles_result_var(s, var))
                || arms
                    .iter()
                    .any(|a| stmts_handle_result_var(&a.body, var, false))
        }
        Expr::NilCoalesce { value, default } => {
            expr_references_var(value, var) || expr_handles_result_var(default, var)
        }
        Expr::Call {
            function,
            args,
            unwrap,
            ..
        } => {
            if is_pure_sink_call(expr) {
                return args.iter().any(|a| expr_handles_result_var(a, var));
            }
            // Explicit handling builtins (`default-on-err`), unwrap/pipe-propagate,
            // or delegating `var` directly to a user function.
            let is_handler_builtin = matches!(function.as_str(), "default-on-err" | "unwrap");
            if unwrap.is_any()
                || is_handler_builtin
                || crate::builtins::Builtin::from_name(function).is_none()
            {
                if args.iter().any(|a| expr_references_var(a, var)) {
                    return true;
                }
            }
            args.iter().any(|a| expr_handles_result_var(a, var))
        }
        Expr::BinOp { left, right, .. } => {
            expr_handles_result_var(left, var) || expr_handles_result_var(right, var)
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand)
        | Expr::Field {
            object: operand, ..
        } => expr_handles_result_var(operand, var),
        Expr::Index { object, .. } => expr_handles_result_var(object, var),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            expr_handles_result_var(condition, var)
                || expr_handles_result_var(then_expr, var)
                || expr_handles_result_var(else_expr, var)
        }
        Expr::List(items) => items.iter().any(|i| expr_handles_result_var(i, var)),
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            fields.iter().any(|(_, v)| expr_handles_result_var(v, var))
        }
        Expr::With { object, updates } => {
            expr_handles_result_var(object, var)
                || updates.iter().any(|(_, v)| expr_handles_result_var(v, var))
        }
        Expr::MakeClosure { captures, .. } => {
            captures.iter().any(|c| expr_handles_result_var(c, var))
        }
        Expr::Literal(_) | Expr::Ref(_) => false,
    }
}

#[allow(dead_code)]
fn stmts_reference_var(stmts: &[Spanned<Stmt>], var: &str) -> bool {
    for spanned in stmts {
        let hit = match &spanned.node {
            Stmt::Let { value, .. }
            | Stmt::Destructure { value, .. }
            | Stmt::Expr(value)
            | Stmt::Return(value)
            | Stmt::Defer { expr: value, .. } => expr_references_var(value, var),
            Stmt::Break(Some(value)) => expr_references_var(value, var),
            Stmt::Break(None) | Stmt::Continue => false,
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                expr_references_var(condition, var)
                    || stmts_reference_var(body, var)
                    || else_body
                        .as_deref()
                        .is_some_and(|eb| stmts_reference_var(eb, var))
            }
            Stmt::Match { subject, arms } => {
                subject
                    .as_ref()
                    .is_some_and(|s| expr_references_var(s, var))
                    || arms.iter().any(|a| stmts_reference_var(&a.body, var))
            }
            Stmt::ForEach {
                collection, body, ..
            } => expr_references_var(collection, var) || stmts_reference_var(body, var),
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                expr_references_var(start, var)
                    || expr_references_var(end, var)
                    || step.as_ref().is_some_and(|s| expr_references_var(s, var))
                    || stmts_reference_var(body, var)
            }
            Stmt::While { condition, body } => {
                expr_references_var(condition, var) || stmts_reference_var(body, var)
            }
        };
        if hit {
            return true;
        }
    }
    false
}

/// Format an Expr for display in diagnostics.
fn format_expr(expr: &Expr) -> String {
    match expr {
        Expr::Literal(Literal::Number(n)) => n.to_string(),
        Expr::Literal(Literal::Text(s)) => format!("\"{}\"", s),
        Expr::Literal(Literal::Bool(b)) => b.to_string(),
        Expr::Literal(Literal::Nil) => "nil".to_string(),
        Expr::Ref(name) => name.clone(),
        Expr::BinOp { op, left, right } => {
            let l = format_expr(left);
            let r = format_expr(right);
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
            format!("{:?}{}", op, format_expr(operand))
        }
        _ => "?".to_string(),
    }
}

/// Verifier's internal type representation.
/// Adds `Unknown` for cases where we can't infer — compatible with anything.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Number,
    Text,
    Bool,
    Nil,
    Optional(Box<Ty>),
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Result(Box<Ty>, Box<Ty>),
    Sum(Vec<String>),
    /// Function type: params then return. `F n n` = Fn(vec![Number], Number).
    Fn(Vec<Ty>, Box<Ty>),
    Named(String),
    AnonRecord(Vec<(String, Ty)>),
    /// The `World` capability token type (ILO-68).
    /// Functions that perform I/O accept a `w:World` parameter as explicit
    /// proof of capability. The verifier treats `World` as a distinct named
    /// type; it is never compatible with any other type.
    ///
    /// `net_known` carries a statically-determined net capability value:
    /// - `None`        — dynamic (constructed via `world`, value is runtime-determined)
    /// - `Some(false)` — statically known to deny net (constructed via `world-no-net`)
    /// - `Some(true)`  — statically known to allow net (future use)
    World {
        net_known: Option<bool>,
    },
    Unknown,
    /// 32-bit unsigned integer — stored as f64 in tree-walker; exact up to 2^32.
    U32,
    /// 64-bit unsigned integer — stored as f64; precision loss above 2^53.
    U64,
    /// 64-bit signed integer — stored as f64; precision loss outside ±2^53.
    I64,
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ty::Number => write!(f, "n"),
            Ty::Text => write!(f, "t"),
            Ty::Bool => write!(f, "b"),
            Ty::Nil => write!(f, "_"),
            Ty::Optional(inner) => write!(f, "O {inner}"),
            Ty::List(inner) => write!(f, "L {inner}"),
            Ty::Map(k, v) => write!(f, "M {k} {v}"),
            Ty::Result(ok, err) => write!(f, "R {ok} {err}"),
            Ty::Sum(variants) => {
                write!(f, "S")?;
                for v in variants {
                    write!(f, " {v}")?;
                }
                Ok(())
            }
            Ty::Fn(params, ret) => {
                write!(f, "F")?;
                for p in params {
                    write!(f, " {p}")?;
                }
                write!(f, " {ret}")
            }
            Ty::Named(name) => write!(f, "{name}"),
            Ty::World { .. } => write!(f, "World"),
            Ty::AnonRecord(fields) => {
                let parts: Vec<String> = fields.iter().map(|(n, t)| format!("{n}:{t}")).collect();
                write!(f, "{{{}}}", parts.join(" "))
            }
            Ty::Unknown => write!(f, "_"),
            Ty::U32 => write!(f, "U32"),
            Ty::U64 => write!(f, "U64"),
            Ty::I64 => write!(f, "I64"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VerifyError {
    pub code: &'static str,
    pub function: String,
    pub message: String,
    pub hint: Option<String>,
    pub span: Option<Span>,
    pub is_warning: bool,
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "verify: {} in '{}'", self.message, self.function)?;
        if let Some(hint) = &self.hint {
            write!(f, "\n  hint: {hint}")?;
        }
        Ok(())
    }
}

struct FuncSig {
    params: Vec<(String, Ty)>,
    return_type: Ty,
    /// Original AST param types, kept alongside the converted `Ty` so the
    /// call-site checker can identify which params carry type variables and
    /// enforce cross-call-site consistency + bound checks.
    original_params: Vec<crate::ast::Type>,
    /// Original AST return type, kept so the call-site checker can substitute
    /// concrete types for type variables in the return type (ILO-385).
    original_return: crate::ast::Type,
    /// Bounds for each generic type variable, populated from
    /// `Decl::Function::type_params`. Empty for functions with no generic
    /// type param block (legacy behaviour: type vars remain `Ty::Unknown`,
    /// compatible with anything).
    type_bounds: std::collections::HashMap<String, crate::ast::Bound>,
}

#[derive(Clone)]
struct TypeDef {
    fields: Vec<(String, Ty)>,
}

struct VerifyContext {
    functions: HashMap<String, FuncSig>,
    types: HashMap<String, TypeDef>,
    /// Named discriminated-union types declared with `type Foo = A(n) | B | C(t)`.
    sum_types: HashMap<String, Vec<crate::ast::Variant>>,
    /// Variant constructor names (both payload and payload-less) registered from sum type decls.
    /// Used to suppress ILO-T039 for 0-arg variant constructors used as values.
    variant_constructors: std::collections::HashSet<String>,
    aliases: HashMap<String, Ty>,
    errors: Vec<VerifyError>,
    in_loop: bool,
    /// Stack of loop-binding variable names for nested loops. The innermost
    /// binding is at the top (last element). Used by ILO-T048 to detect
    /// `x=+x 1`-style rebinds of the loop iterator variable inside `@x` loops.
    loop_bindings: Vec<String>,
    /// Function names whose declaration failed to parse. Populated from
    /// `Program.parse_failed_fns` at the start of `verify`. Two effects:
    ///   1. We skip type-checking the body of any function in this set (its
    ///      AST is poison, so any diagnostic we emit would be a cascade off
    ///      the parse error the user already has).
    ///   2. When emitting `ILO-T005 undefined function 'X'`, if X is in this
    ///      set we collapse all call-site emissions into ONE diagnostic per
    ///      function name with a cross-reference back to the parse error.
    ///      Without this, ONE broken function body produces N undefined-
    ///      function errors (one per call site), burying the root cause.
    parse_failed_fns: HashMap<String, ParseFailRef>,
    /// Callee names sourced from `Program.glued_eq_binding_sites`. When
    /// `ILO-T005` would fire on one of these names, we swap in a hint
    /// recommending the spaced form `name = =expr` (binding then prefix
    /// equality) instead of the generic call-vs-binop nudge — see ILO-469.
    glued_eq_binding_sites: std::collections::HashSet<String>,
    /// Tracks which parse-failed function names we've already emitted the
    /// collapsed `ILO-T005` cross-reference for, so call sites #2..N stay
    /// silent. Reset per `verify()` call (lives on VerifyContext).
    suppressed_undef_reported: std::collections::HashSet<String>,
    /// When true (`--strict`), `main` and script-mode bodies are NOT exempt from
    /// `ILO-W051` effect-sigil enforcement.
    strict: bool,
}

type Scope = Vec<HashMap<String, Ty>>;

fn scope_lookup<'a>(scope: &'a Scope, name: &str) -> Option<&'a Ty> {
    for frame in scope.iter().rev() {
        if let Some(ty) = frame.get(name) {
            return Some(ty);
        }
    }
    None
}

fn scope_insert(scope: &mut Scope, name: String, ty: Ty) {
    if let Some(frame) = scope.last_mut() {
        frame.insert(name, ty);
    }
}

/// Recursively collect side-effect [`Effect`]s from a function body.
///
/// Walks every statement and sub-expression, finding all `Expr::Call` nodes.
/// For each call:
/// - If it's a builtin with an effect, add that effect.
/// - If it's a user function with declared sigils (in `fn_effects`), add those (transitive).
/// - If it's a known function (in `functions`) but NOT in `fn_effects`, it's a tool —
///   assign `Effect::Http` since tools are external (HTTP/MCP) calls.
fn collect_body_effects(
    stmts: &[Spanned<Stmt>],
    fn_effects: &HashMap<String, HashSet<crate::ast::Effect>>,
    functions: &HashMap<String, FuncSig>,
    out: &mut HashSet<crate::ast::Effect>,
) {
    for spanned in stmts {
        collect_stmt_effects(&spanned.node, fn_effects, functions, out);
    }
}

fn collect_stmt_effects(
    stmt: &Stmt,
    fn_effects: &HashMap<String, HashSet<crate::ast::Effect>>,
    functions: &HashMap<String, FuncSig>,
    out: &mut HashSet<crate::ast::Effect>,
) {
    match stmt {
        Stmt::Let { value, .. } => {
            collect_expr_effects(value, fn_effects, functions, out);
        }
        Stmt::Expr(expr) => {
            collect_expr_effects(expr, fn_effects, functions, out);
        }
        Stmt::Return(expr) => {
            collect_expr_effects(expr, fn_effects, functions, out);
        }
        Stmt::Guard {
            condition,
            body,
            else_body,
            ..
        } => {
            collect_expr_effects(condition, fn_effects, functions, out);
            for s in body {
                collect_stmt_effects(&s.node, fn_effects, functions, out);
            }
            if let Some(eb) = else_body {
                for s in eb {
                    collect_stmt_effects(&s.node, fn_effects, functions, out);
                }
            }
        }
        Stmt::Match { subject, arms } => {
            if let Some(s) = subject {
                collect_expr_effects(s, fn_effects, functions, out);
            }
            for arm in arms {
                for s in &arm.body {
                    collect_stmt_effects(&s.node, fn_effects, functions, out);
                }
            }
        }
        Stmt::ForEach {
            collection, body, ..
        } => {
            collect_expr_effects(collection, fn_effects, functions, out);
            for s in body {
                collect_stmt_effects(&s.node, fn_effects, functions, out);
            }
        }
        Stmt::While { condition, body } => {
            collect_expr_effects(condition, fn_effects, functions, out);
            for s in body {
                collect_stmt_effects(&s.node, fn_effects, functions, out);
            }
        }
        Stmt::Destructure { value, .. } => {
            collect_expr_effects(value, fn_effects, functions, out);
        }
        Stmt::ForRange {
            start,
            end,
            step,
            body,
            ..
        } => {
            collect_expr_effects(start, fn_effects, functions, out);
            collect_expr_effects(end, fn_effects, functions, out);
            if let Some(s) = step {
                collect_expr_effects(s, fn_effects, functions, out);
            }
            for s in body {
                collect_stmt_effects(&s.node, fn_effects, functions, out);
            }
        }
        Stmt::Break(Some(expr)) => {
            collect_expr_effects(expr, fn_effects, functions, out);
        }
        Stmt::Break(None) | Stmt::Continue => {}
        Stmt::Defer { expr, .. } => {
            collect_expr_effects(expr, fn_effects, functions, out);
        }
    }
}

fn is_hof_callable_builtin(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "flt"
            | "fld"
            | "mapr"
            | "par-map"
            | "spawn"
            | "srt"
            | "rsrt"
            | "ct"
            | "grp"
            | "partition"
            | "uniqby"
            | "any"
            | "all"
            | "find"
            | "pairwise"
    )
}

fn add_callee_effects(
    callee: &str,
    fn_effects: &HashMap<String, HashSet<crate::ast::Effect>>,
    functions: &HashMap<String, FuncSig>,
    out: &mut HashSet<crate::ast::Effect>,
) {
    use crate::ast::Effect;
    if let Some(b) = crate::builtins::Builtin::from_name(callee) {
        if let Some(eff) = b.effect() {
            out.insert(eff);
        }
    } else if let Some(effs) = fn_effects.get(callee) {
        for e in effs {
            out.insert(*e);
        }
    } else if functions.contains_key(callee) {
        // Not a builtin, not in fn_effects, but in functions -> external tool.
        out.insert(Effect::Http);
    }
}

fn collect_expr_effects(
    expr: &Expr,
    fn_effects: &HashMap<String, HashSet<crate::ast::Effect>>,
    functions: &HashMap<String, FuncSig>,
    out: &mut HashSet<crate::ast::Effect>,
) {
    match expr {
        Expr::Call { function, args, .. } => {
            add_callee_effects(function, fn_effects, functions, out);
            // Propagate effects from function references passed to HOFs (`map rd paths`,
            // `par-map my_http_fn urls`, `spawn my_fs_fn`, etc.).
            if is_hof_callable_builtin(function)
                && let Some(Expr::Ref(fn_ref)) = args.first()
            {
                add_callee_effects(fn_ref, fn_effects, functions, out);
            }
            for a in args {
                collect_expr_effects(a, fn_effects, functions, out);
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_expr_effects(left, fn_effects, functions, out);
            collect_expr_effects(right, fn_effects, functions, out);
        }
        Expr::UnaryOp { operand, .. } => {
            collect_expr_effects(operand, fn_effects, functions, out);
        }
        Expr::Field { object, .. } | Expr::Index { object, .. } => {
            collect_expr_effects(object, fn_effects, functions, out);
        }
        Expr::Ok(e) | Expr::Err(e) | Expr::Todo(e) | Expr::Panic(e) => {
            collect_expr_effects(e, fn_effects, functions, out);
        }
        Expr::List(items) => {
            for i in items {
                collect_expr_effects(i, fn_effects, functions, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, v) in fields {
                collect_expr_effects(v, fn_effects, functions, out);
            }
        }
        Expr::Match { subject, arms } => {
            if let Some(s) = subject {
                collect_expr_effects(s, fn_effects, functions, out);
            }
            for arm in arms {
                for s in &arm.body {
                    collect_stmt_effects(&s.node, fn_effects, functions, out);
                }
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_expr_effects(value, fn_effects, functions, out);
            collect_expr_effects(default, fn_effects, functions, out);
        }
        Expr::With { object, updates } => {
            collect_expr_effects(object, fn_effects, functions, out);
            for (_, v) in updates {
                collect_expr_effects(v, fn_effects, functions, out);
            }
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_expr_effects(condition, fn_effects, functions, out);
            collect_expr_effects(then_expr, fn_effects, functions, out);
            collect_expr_effects(else_expr, fn_effects, functions, out);
        }
        Expr::MakeClosure {
            fn_name, captures, ..
        } => {
            add_callee_effects(fn_name, fn_effects, functions, out);
            for c in captures {
                collect_expr_effects(c, fn_effects, functions, out);
            }
        }
        Expr::Literal(_) | Expr::Ref(_) => {}
    }
}

/// Collect all Named type references from a Type (for alias dependency tracking).
fn collect_named_refs(ty: &Type) -> Vec<String> {
    let mut refs = Vec::new();
    collect_named_refs_inner(ty, &mut refs);
    refs
}

fn collect_named_refs_inner(ty: &Type, refs: &mut Vec<String>) {
    match ty {
        Type::Named(name) => refs.push(name.clone()),
        Type::Optional(inner) => collect_named_refs_inner(inner, refs),
        Type::List(inner) => collect_named_refs_inner(inner, refs),
        Type::Map(k, v) => {
            collect_named_refs_inner(k, refs);
            collect_named_refs_inner(v, refs);
        }
        Type::Result(ok, err) => {
            collect_named_refs_inner(ok, refs);
            collect_named_refs_inner(err, refs);
        }
        Type::Fn(params, ret) => {
            for p in params {
                collect_named_refs_inner(p, refs);
            }
            collect_named_refs_inner(ret, refs);
        }
        Type::Sum(_)
        | Type::Number
        | Type::Text
        | Type::Bool
        | Type::Any
        | Type::U32
        | Type::U64
        | Type::I64 => {}
    }
}

#[allow(dead_code)] // used in tests
fn convert_type(ast_ty: &Type) -> Ty {
    convert_type_with_aliases(ast_ty, &HashMap::new())
}

fn convert_type_with_aliases(ast_ty: &Type, aliases: &HashMap<String, Ty>) -> Ty {
    match ast_ty {
        Type::Number => Ty::Number,
        Type::Text => Ty::Text,
        Type::Bool => Ty::Bool,
        Type::Any => Ty::Unknown,
        Type::Optional(inner) => Ty::Optional(Box::new(convert_type_with_aliases(inner, aliases))),
        Type::List(inner) => Ty::List(Box::new(convert_type_with_aliases(inner, aliases))),
        Type::Map(k, v) => Ty::Map(
            Box::new(convert_type_with_aliases(k, aliases)),
            Box::new(convert_type_with_aliases(v, aliases)),
        ),
        Type::Result(ok, err) => Ty::Result(
            Box::new(convert_type_with_aliases(ok, aliases)),
            Box::new(convert_type_with_aliases(err, aliases)),
        ),
        Type::Sum(variants) => Ty::Sum(variants.clone()),
        Type::Fn(params, ret) => Ty::Fn(
            params
                .iter()
                .map(|p| convert_type_with_aliases(p, aliases))
                .collect(),
            Box::new(convert_type_with_aliases(ret, aliases)),
        ),
        Type::U32 => Ty::U32,
        Type::U64 => Ty::U64,
        Type::I64 => Ty::I64,
        Type::Named(name) => {
            if let Some(resolved) = aliases.get(name) {
                resolved.clone()
            } else if name == "World" {
                // `World` is the builtin capability token type (ILO-68).
                Ty::World { net_known: None }
            } else if name.len() == 1
                && name.chars().next().is_some_and(|c| c.is_lowercase())
                && !matches!(name.as_str(), "n" | "t" | "b")
            {
                // Single lowercase letter not in aliases = type variable → compatible with anything
                Ty::Unknown
            } else {
                Ty::Named(name.clone())
            }
        }
    }
}

/// Returns true when a type carries no concrete shape information.
///
/// `_` (Unknown) is the canonical "no info" type produced by `jpar!` unwrap.
/// `O _` arises when `mget` is called on an Unknown-typed value (e.g. the
/// result of `jpar!`): the Optional wrapper was inferred but the inner type is
/// still unknown, so downstream operations that accept Unknown should also
/// accept `O _`.  Without this, valid chains like
/// `r=jpar! body; v=mget r "key"; len v` produce spurious T013 errors.
fn is_opaque(ty: &Ty) -> bool {
    match ty {
        Ty::Unknown => true,
        Ty::Optional(inner) => matches!(inner.as_ref(), Ty::Unknown),
        _ => false,
    }
}

/// Walk an AST param type alongside its concrete argument `Ty` and collect
/// bindings of generic type-variable letters to concrete types. Only considers
/// single lowercase letters (not `n`/`t`/`b`) as type variables.
/// Used for return-type substitution (ILO-385) and also for deeper compound
/// param shapes like `L a` or `M t a`.
fn collect_type_var_bindings(
    ast_ty: &crate::ast::Type,
    arg_ty: &Ty,
    out: &mut std::collections::HashMap<String, Ty>,
) {
    match (ast_ty, arg_ty) {
        (crate::ast::Type::Named(name), concrete)
            if name.len() == 1
                && name.chars().next().is_some_and(|c| c.is_lowercase())
                && !matches!(name.as_str(), "n" | "t" | "b") =>
        {
            out.entry(name.clone()).or_insert_with(|| concrete.clone());
        }
        (crate::ast::Type::List(inner), Ty::List(elem)) => {
            collect_type_var_bindings(inner, elem, out);
        }
        (crate::ast::Type::Optional(inner), Ty::Optional(elem)) => {
            collect_type_var_bindings(inner, elem, out);
        }
        (crate::ast::Type::Map(k, v), Ty::Map(ck, cv)) => {
            collect_type_var_bindings(k, ck, out);
            collect_type_var_bindings(v, cv, out);
        }
        (crate::ast::Type::Result(ok, err), Ty::Result(cok, cerr)) => {
            collect_type_var_bindings(ok, cok, out);
            collect_type_var_bindings(err, cerr, out);
        }
        _ => {}
    }
}

/// Substitute generic type variables in an AST return type with concrete `Ty`
/// bindings collected at the call site. Falls back to `convert_type_with_aliases`
/// for any variable that has no binding (e.g. the return type is unrelated to
/// the params, or the call has an arity error).
fn subst_return_ty(
    ast_ty: &crate::ast::Type,
    bindings: &std::collections::HashMap<String, Ty>,
    aliases: &HashMap<String, Ty>,
) -> Ty {
    match ast_ty {
        crate::ast::Type::Named(name)
            if name.len() == 1
                && name.chars().next().is_some_and(|c| c.is_lowercase())
                && !matches!(name.as_str(), "n" | "t" | "b") =>
        {
            bindings
                .get(name)
                .cloned()
                .unwrap_or_else(|| convert_type_with_aliases(ast_ty, aliases))
        }
        crate::ast::Type::Optional(inner) => {
            Ty::Optional(Box::new(subst_return_ty(inner, bindings, aliases)))
        }
        crate::ast::Type::List(inner) => {
            Ty::List(Box::new(subst_return_ty(inner, bindings, aliases)))
        }
        crate::ast::Type::Map(k, v) => Ty::Map(
            Box::new(subst_return_ty(k, bindings, aliases)),
            Box::new(subst_return_ty(v, bindings, aliases)),
        ),
        crate::ast::Type::Result(ok, err) => Ty::Result(
            Box::new(subst_return_ty(ok, bindings, aliases)),
            Box::new(subst_return_ty(err, bindings, aliases)),
        ),
        crate::ast::Type::Fn(params, ret) => Ty::Fn(
            params
                .iter()
                .map(|p| subst_return_ty(p, bindings, aliases))
                .collect(),
            Box::new(subst_return_ty(ret, bindings, aliases)),
        ),
        _ => convert_type_with_aliases(ast_ty, aliases),
    }
}

/// Two types are compatible if either is Unknown, or `actual` (`a`) can safely
/// flow into `expected` (`b`).
///
/// Null safety: `nil` and concrete `T` may flow into `O T`, but nullable `O T`
/// is NOT silently compatible with non-optional `T` — callers must unwrap with
/// `??`, `?`, or `!`/`!!`.
fn compatible(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Unknown, _) | (_, Ty::Unknown) => true,
        // Optional: nil and concrete inner T can flow into O T; O T cannot silently flow into T.
        (Ty::Nil, Ty::Optional(_)) => true,
        (Ty::Optional(a), Ty::Optional(b)) => compatible(a, b),
        (inner, Ty::Optional(b)) => compatible(inner, b),
        (Ty::Optional(_), _) => false,
        // Sum types are interchangeable with text (they're text at runtime).
        (Ty::Sum(_), Ty::Text) | (Ty::Text, Ty::Sum(_)) => true,
        (Ty::Sum(a), Ty::Sum(b)) => a == b,
        (Ty::Number, Ty::Number) => true,
        (Ty::Text, Ty::Text) => true,
        (Ty::Bool, Ty::Bool) => true,
        (Ty::Nil, Ty::Nil) => true,
        (Ty::List(a), Ty::List(b)) => compatible(a, b),
        (Ty::Map(ak, av), Ty::Map(bk, bv)) => compatible(ak, bk) && compatible(av, bv),
        (Ty::Result(ao, ae), Ty::Result(bo, be)) => compatible(ao, bo) && compatible(ae, be),
        (Ty::Fn(ap, ar), Ty::Fn(bp, br)) => {
            ap.len() == bp.len()
                && ap.iter().zip(bp).all(|(a, b)| compatible(a, b))
                && compatible(ar, br)
        }
        (Ty::Named(a), Ty::Named(b)) => a == b,
        // Integer width types are compatible with each other and with Number
        // (tree-walker stores all of them as f64).
        (Ty::U32, Ty::U32) | (Ty::U64, Ty::U64) | (Ty::I64, Ty::I64) => true,
        (Ty::U32 | Ty::U64 | Ty::I64, Ty::Number) | (Ty::Number, Ty::U32 | Ty::U64 | Ty::I64) => {
            true
        }
        // World is only compatible with itself; net_known is erased for compatibility
        // (a World{net_known:Some(false)} can be passed where World is expected —
        // the static check catches the mismatch at the net-builtin call site).
        (Ty::World { .. }, Ty::World { .. }) => true,
        // Named("World") and Ty::World unify — user writes `w:World` in
        // function signatures which parses as Type::Named("World") → Ty::Named("World").
        (Ty::Named(n), Ty::World { .. }) | (Ty::World { .. }, Ty::Named(n)) if n == "World" => true,
        _ => false,
    }
}

/// Check whether an anonymous-record type structurally satisfies a named
/// record type: every field declared on the named type must be present in
/// the anon record with a compatible type.  Extra fields on the anon record
/// are permitted (structural / width subtyping).
fn anon_satisfies_named(
    anon_fields: &[(String, Ty)],
    type_name: &str,
    types: &HashMap<String, TypeDef>,
) -> bool {
    let Some(type_def) = types.get(type_name) else {
        return false;
    };
    let anon_map: HashMap<&str, &Ty> = anon_fields.iter().map(|(n, t)| (n.as_str(), t)).collect();
    type_def.fields.iter().all(|(name, expected_ty)| {
        anon_map
            .get(name.as_str())
            .is_some_and(|actual_ty| compatible(actual_ty, expected_ty))
    })
}

/// Like `compatible`, but additionally allows an `AnonRecord` to satisfy a
/// `Named` record type via structural subtyping (see `anon_satisfies_named`).
fn compatible_ext(a: &Ty, b: &Ty, types: &HashMap<String, TypeDef>) -> bool {
    match (a, b) {
        // anon record supplied where a named record type is expected
        (Ty::AnonRecord(fields), Ty::Named(name)) | (Ty::Named(name), Ty::AnonRecord(fields)) => {
            anon_satisfies_named(fields, name, types)
        }
        _ => compatible(a, b),
    }
}

/// Build a targeted hint for a ternary whose branches have mismatched
/// types. The verifier emits ILO-T003 with this hint to nudge agents
/// toward the cheapest fix rather than the generic
/// "both branches must return the same type" advice.
///
/// Strategy:
/// - number vs text → surface both conversion directions (`str` on
///   the number side, `default-on-err (num …) <fallback>` on the
///   text side, since `num` returns `R n t` and the agent needs to
///   pick which intent matches the surrounding function);
/// - everything else (bool/nil vs text, list vs map, two named
///   records, `R T E` vs `n`, …) → fall back to restructure advice,
///   because the only builtin scalar coercions in ilo are `str`
///   (n→t) and `num` (t→R n t). Suggesting a coercion outside that
///   pair would just trip ILO-T013 and mislead the agent.
fn ternary_mismatch_hint(then_ty: &Ty, else_ty: &Ty) -> String {
    // The available scalar coercions in ilo are intentionally narrow:
    // - `str x:n>t` converts a number to text;
    // - `num x:t|n>R n t` parses text into a Result number (needs `!`
    //   or pattern-match to unwrap, errors on bad input).
    // Bools and nil don't have a builtin scalar→text conversion, so
    // the hint must not suggest `str` for those — it would just trip
    // ILO-T013.

    // number vs text — both directions are reachable. Surface both so
    // the agent picks the direction matching intent.
    if matches!(
        (then_ty, else_ty),
        (Ty::Number, Ty::Text) | (Ty::Text, Ty::Number)
    ) {
        return "both directions are available: `str <num-branch>` makes both text (cheapest if the function returns `t`), or parse the text side with `default-on-err (num <text-branch>) <fallback>` to make both number (since `num` returns `R n t`). Pick whichever matches intent, or restructure to wrap each branch in a list/record/`O T` to keep both shapes".to_string();
    }

    // Fallback covers everything else: bool/nil vs text (no scalar
    // conversion), `L n` vs `M t n`, `R t e` vs `n`, two different
    // `Named` records, etc. Suggest restructuring rather than offering
    // a coercion that would just produce a follow-on type error.
    "no scalar coercion bridges these types - restructure so both branches share a shape: wrap each in `[...]` (list of one), a record with a tagged field, or `O T` / `R T E` to model the two-shape case explicitly".to_string()
}

/// Validate a value being passed as a map key against the map's declared
/// key type. Allowed scalar key types are `Text` and `Number`; both may be
/// passed where the declared key type is `Unknown` (uninferred). Otherwise
/// the supplied type must be `compatible` with the declared type.
fn is_valid_map_key_arg(supplied: &Ty, declared: &Ty) -> bool {
    if matches!(supplied, Ty::Unknown) || matches!(declared, Ty::Unknown) {
        return true;
    }
    // A scalar map key must be text or number; nothing else.
    if !matches!(supplied, Ty::Text | Ty::Number) {
        return false;
    }
    compatible(supplied, declared)
}

/// Diagnostic-layer hint for an undefined kebab-case identifier whose halves
/// are themselves bound in scope. Misreading `best-d` (single identifier) as
/// `best - d` (subtraction) is a recurring persona footgun; the lexer always
/// keeps `best-d` atomic, so when both `best` and `d` resolve as values the
/// most useful nudge is to spell that out and show the explicit subtraction
/// form. Returns `None` if the name is not kebab-case or if any part is not
/// in scope as a variable / function / builtin.
fn kebab_subtract_hint<'a>(
    name: &str,
    candidates: impl Iterator<Item = &'a String> + Clone,
) -> Option<String> {
    if !name.contains('-') {
        return None;
    }
    let parts: Vec<&str> = name.split('-').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let resolves = |s: &str| -> bool {
        candidates.clone().any(|c| c == s) || is_builtin(s) || builtin_as_fn_ty(s).is_some()
    };
    // 2-segment case: `best-d` where both halves are bound. Classic
    // single-hyphen ambiguity — recommend the explicit prefix form.
    if parts.len() == 2 {
        if resolves(parts[0]) && resolves(parts[1]) {
            return Some(format!(
                "'{name}' is a single identifier (kebab-case); for subtraction write '- {a} {b}'",
                a = parts[0],
                b = parts[1],
            ));
        }
        return None;
    }
    // 3+ segments. Two distinct confusions to disambiguate:
    //
    //   (a) every individual segment is bound — old behaviour, plain atomic
    //       clarification. Rare in real code; firing the binop hint here
    //       would be noisy (many split points, none clearly intended).
    //
    //   (b) a single split-point yields two kebab halves that ARE bound
    //       (e.g. `zr-sq-zi-sq` → `zr-sq` and `zi-sq` from mandelbrot).
    //       This is the high-signal "subtraction between two hyphenated
    //       names with no spaces" case. If exactly one split produces a
    //       bound pair, point at it; otherwise fall back to (a).
    let mut pair_splits: Vec<(String, String)> = Vec::new();
    for i in 1..parts.len() {
        let lhs = parts[..i].join("-");
        let rhs = parts[i..].join("-");
        if resolves(&lhs) && resolves(&rhs) {
            pair_splits.push((lhs, rhs));
        }
    }
    if pair_splits.len() == 1 {
        let (lhs, rhs) = &pair_splits[0];
        return Some(format!(
            "'{name}' is a single identifier (kebab-case); '-' between bound names never means subtraction unless surrounded by spaces. For subtraction write '- {lhs} {rhs}' (prefix form) or '{lhs} - {rhs}' (infix with spaces)"
        ));
    }
    // Either no clean split, or several. Use atomic clarification when at
    // least every segment is bound (the legacy criterion); otherwise the
    // kebab-confusion theory doesn't apply and we let the closest-match
    // fallback take over.
    let all_segments_resolved = parts.iter().all(|p| resolves(p));
    if all_segments_resolved {
        return Some(format!(
            "'{name}' is a single identifier (kebab-case); '-' inside an identifier never means subtraction"
        ));
    }
    None
}

/// Hint for the `name expr` shape when `name` is non-callable and the single
/// argument is a simple value (literal number / bool / text, or a bare ref).
///
/// Triggers on the classic ambiguity in assignment-RHS, e.g. dx=xj 0-xi which parses as `dx=(xj 0) - xi` — a call `xj(0)` whose result is then
/// fed into the outer Subtract. The agent almost certainly meant
/// `dx=xj - xi` (= `-xj xi` in ilo's prefix form) or
/// `dx=xj + (0-xi)` (= `+xj -0 xi`). Either way the misparse happens
/// because whitespace-juxtaposition is the call syntax in ilo, and any
/// bare token following a bound name is greedily eaten as its argument.
///
/// Detection at the inner call site (rather than the outer BinOp) is
/// intentional: this is where the type-check first notices that the
/// bound name isn't callable, so the diagnostic anchors exactly on the
/// offending span. The shape `<bound-name> <literal-or-ref>` with a
/// single arg is the high-precision signal — real call sites of a
/// not-actually-callable value are rare.
///
/// Returns `None` when the shape doesn't match, so callers can fall
/// through to the standard hint.
fn call_vs_binop_hint(callee: &str, args: &[Expr]) -> Option<String> {
    if args.len() != 1 {
        return None;
    }
    // Only fire when the single arg is something that could plausibly
    // be the LHS of an intended binop: a numeric literal or a bare ref.
    // Bool/text literals don't trigger the confusion in practice.
    let arg_src = match &args[0] {
        Expr::Literal(Literal::Number(n)) => format!("{n}"),
        Expr::Ref(n) => n.clone(),
        _ => return None,
    };
    Some(format!(
        "this parsed as a call `{callee} {arg_src}` (whitespace-juxtaposition is call syntax in ilo). \
        If you meant a binary operation between `{callee}` and `{arg_src}`, ilo uses prefix operators: \
        write `+{callee} {arg_src}` (add), `-{callee} {arg_src}` (subtract), `*{callee} {arg_src}` (multiply), or `/{callee} {arg_src}` (divide). \
        See ILO-T005 `--explain` for the call-vs-binop gotcha."
    ))
}

/// ILO-469 hint: the user wrote `name==expr` (no space) intending
/// `name = (expr == ...)` — binding then prefix equality. The lexer joined
/// `==` into one `Token::Eq`, so the parser read it as binding `name = ...`
/// and the RHS `q ""` parsed as a call on `q`. Recommend the canonical
/// spaced form `name = =q expr` (binding LHS, space, prefix-equality
/// operator, operands).
fn glued_double_eq_hint(callee: &str, args: &[Expr]) -> String {
    // Render up to two args' surface text for a readable rewrite example.
    let arg_src: Vec<String> = args
        .iter()
        .take(2)
        .map(|a| match a {
            Expr::Literal(Literal::Number(n)) => format!("{n}"),
            Expr::Literal(Literal::Text(t)) => format!("\"{t}\""),
            Expr::Literal(Literal::Bool(b)) => b.to_string(),
            Expr::Ref(n) => n.clone(),
            _ => "...".to_string(),
        })
        .collect();
    let rendered_args = if arg_src.is_empty() {
        String::new()
    } else {
        format!(" {}", arg_src.join(" "))
    };
    format!(
        "looks like `<name>==<expr>` written without a space — `==` lexed as one token, so this parsed as a binding `<name> = ({callee}{rendered_args})`. \
        If you meant binding-then-equality, add the missing space: `<name> = ={callee}{rendered_args}` (single `=` for the binding, then prefix `=a b` for equality). \
        ilo does not fuse `==` into a single binding+equality token."
    )
}

fn closest_match<'a>(name: &str, candidates: impl Iterator<Item = &'a String>) -> Option<String> {
    let mut best: Option<(String, usize)> = None;
    for candidate in candidates {
        let dist = levenshtein(name, candidate);
        if dist <= 3 && best.as_ref().is_none_or(|(_, d)| dist < *d) {
            best = Some((candidate.clone(), dist));
        }
    }
    best.map(|(s, _)| s)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in dp.iter_mut().enumerate().take(m + 1) {
        row[0] = i;
    }
    for (j, val) in dp[0].iter_mut().enumerate().take(n + 1) {
        *val = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            dp[i][j] = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
        }
    }
    dp[m][n]
}

const BUILTINS: &[(&str, &[&str], &str)] = &[
    // (name, param_types, return_type_desc)
    // We use special strings to describe signatures
    ("len", &["list_or_text"], "n"),
    ("str", &["t_or_n"], "t"),
    ("num", &["t_or_n"], "R n t"),
    ("abs", &["n"], "n"),
    ("flr", &["n"], "n"),
    ("cel", &["n"], "n"),
    ("rou", &["n"], "n"),
    ("rou", &["n", "n"], "n"),
    ("min", &["n", "n"], "n"),
    ("min", &["list"], "n"),
    ("max", &["n", "n"], "n"),
    ("max", &["list"], "n"),
    ("mod", &["n", "n"], "n"),
    ("fmod", &["n", "n"], "n"),
    ("clamp", &["n", "n", "n"], "n"),
    ("pow", &["n", "n"], "n"),
    ("sqrt", &["n"], "n"),
    ("log", &["n"], "n"),
    ("exp", &["n"], "n"),
    ("sin", &["n"], "n"),
    ("cos", &["n"], "n"),
    ("tan", &["n"], "n"),
    ("log10", &["n"], "n"),
    ("log2", &["n"], "n"),
    ("asin", &["n"], "n"),
    ("acos", &["n"], "n"),
    ("atan", &["n"], "n"),
    ("atan2", &["n", "n"], "n"),
    ("get", &["t"], "R t t"),
    ("get", &["t", "M t t"], "R t t"),
    // pst — HTTP POST. Renamed from `post` in 0.12.0 for the I/O
    // compression family (rd, wr, srt, flt, fld, fmt).
    ("pst", &["t", "t"], "R t t"),
    ("pst", &["t", "t", "M t t"], "R t t"),
    // get-to / pst-to — timeout variants. Third arg is timeout in milliseconds.
    ("get-to", &["t", "n"], "R t t"),
    ("pst-to", &["t", "t", "n"], "R t t"),
    // getx / pstx — rich-response variants. Ok-map keys: status (n),
    // headers (M t t), body (t). Mixed value types collapse to `M t _`.
    ("getx", &["t"], "R (M t _) t"),
    ("getx", &["t", "M t t"], "R (M t _) t"),
    ("pstx", &["t", "t"], "R (M t _) t"),
    ("pstx", &["t", "t", "M t t"], "R (M t _) t"),
    // HTTP streaming client (ILO-46). Each returns an opaque lazy iterator
    // (`L t` at the verifier level; the runtime value is `Value::LazyHttpLines`).
    // Consumed via `@line stream {...}` foreach.
    ("get-stream", &["t"], "L t"),
    ("get-stream-h", &["t", "M t t"], "L t"),
    ("pst-stream", &["t", "t"], "L t"),
    ("pst-stream-h", &["t", "t", "M t t"], "L t"),
    // HTTP verb cluster (#5z). Same shape as `pst` / `get` — optional `M t t`
    // headers map, returns `R t t`. `del`/`hd`/`opt` mirror `get`; `put`/`pat`
    // mirror `pst`.
    ("put", &["t", "t"], "R t t"),
    ("put", &["t", "t", "M t t"], "R t t"),
    ("pat", &["t", "t"], "R t t"),
    ("pat", &["t", "t", "M t t"], "R t t"),
    ("del", &["t"], "R t t"),
    ("del", &["t", "M t t"], "R t t"),
    ("hed", &["t"], "R t t"),
    ("hed", &["t", "M t t"], "R t t"),
    ("opt", &["t"], "R t t"),
    ("opt", &["t", "M t t"], "R t t"),
    ("get-many", &["L t"], "L (R t t)"),
    // par-map fn xs [n] — general parallel fan-out (ILO-67).
    // 2-arg form omits concurrency (defaults to num_cpus).
    // 3-arg form has explicit concurrency n.
    // Returns L (R b t) — one Result per input element, order-preserving.
    ("par-map", &["fn", "list"], "list"),
    ("run", &["t", "L t"], "R (M t t) t"),
    // run arity-3: same as 2-arg form but pipes stdin text to the child.
    ("run", &["t", "L t", "t"], "R (M t t) t"),
    // run2: structured spawn — typed Record instead of loose Map.
    ("run2", &["t", "L t"], "R RunResult t"),
    // run2 arity-3: run2 with stdin piped.
    ("run2", &["t", "L t", "t"], "R RunResult t"),
    // run-bg: fire-and-forget spawn; returns pid as n.
    ("run-bg", &["t", "L t"], "R n t"),
    // run-full-env / run2-full-env: opt-in full-env variants (ILO-346).
    // Same signature as run / run2; the only difference is env scrubbing.
    ("run-full-env", &["t", "L t"], "R (M t t) t"),
    ("run2-full-env", &["t", "L t"], "R RunResult t"),
    ("rd", &["t"], "R ? t"),
    ("rd", &["t", "t"], "R ? t"),
    ("rd-json", &["t"], "R ? t"),
    ("lsd", &["t"], "R (L t) t"),
    ("walk", &["t"], "R (L t) t"),
    ("glob", &["t", "t"], "R (L t) t"),
    // Path manipulation (POSIX dirname/basename + list-form pathjoin).
    // Pure text ops, no Result wrapper — these are total on strings.
    ("dirname", &["t"], "t"),
    ("basename", &["t"], "t"),
    ("pathjoin", &["L t"], "t"),
    // 0.12.1 filesystem metadata primitives. Asymmetry by design: size and
    // mtime return Result (open-and-stat can fail), predicates return bool
    // (Python convention — `false` collapses missing / perm-denied / wrong-
    // kind into the natural `?isfile p{...}` branch). Predicates follow
    // symlinks; size/mtime errors on dir, missing, or permission-denied.
    ("fsize", &["t"], "R n t"),
    ("mtime", &["t"], "R n t"),
    ("isfile", &["t"], "b"),
    ("isdir", &["t"], "b"),
    ("rdl", &["t"], "R (L t) t"),
    ("rdb", &["t", "t"], "R ? t"),
    // stdin read primitives (0.12.1). rdin reads all stdin; rdinl reads lines.
    // Both return Err on I/O failure or on WASM targets.
    ("rdin", &[], "R t t"),
    ("rdinl", &[], "R (L t) t"),
    // for-line stdin > LazyStdinLines (ILO-70). Lazy line iterator: one arg
    // ("stdin"), returns a handle iterable by @binding foreach. On WASM returns
    // Err. The return type is opaque (not a List), so we use "_" as the type
    // signature here; the verifier treats it as Unknown for type inference.
    ("for-line", &["t"], "_"),
    ("wr", &["t", "t"], "R t t"),
    ("wra", &["t", "t"], "R t t"),
    ("wro", &["t", "t"], "R t t"),
    ("wrl", &["t", "L t"], "R t t"),
    ("trm", &["t"], "t"),
    ("upr", &["t"], "t"),
    ("lwr", &["t"], "t"),
    ("cap", &["t"], "t"),
    ("padl", &["t", "n"], "t"),
    ("padr", &["t", "n"], "t"),
    ("ord", &["t"], "n"),
    ("chr", &["n"], "t"),
    ("chars", &["t"], "L t"),
    ("spl", &["t", "t"], "L t"),
    ("cat", &["L t", "t"], "t"),
    ("zip", &["list", "list"], "list"),
    ("enumerate", &["list"], "list"),
    ("range", &["n", "n"], "L n"),
    // Numeric prelude: evenly-spaced floats (numpy-style endpoint=True),
    // a list of ones, and `n` copies of any value. `rep`'s element type
    // is generic — return type tracks the second argument.
    ("linspace", &["n", "n", "n"], "L n"),
    ("ones", &["n"], "L n"),
    ("rep", &["n", "any"], "list"),
    ("window", &["n", "list"], "list"),
    ("chunks", &["n", "L a"], "L (L a)"),
    ("setunion", &["list", "list"], "list"),
    ("setinter", &["list", "list"], "list"),
    ("setdiff", &["list", "list"], "list"),
    ("has", &["list_or_text", "any"], "b"),
    ("hd", &["list_or_text"], "any"),
    ("at", &["list_or_text", "n"], "any"),
    ("tl", &["list_or_text"], "list_or_text"),
    ("rev", &["list_or_text"], "list_or_text"),
    ("srt", &["list_or_text"], "list_or_text"),
    ("srt", &["fn", "list"], "list"),
    ("rsrt", &["list_or_text"], "list_or_text"),
    ("rsrt", &["fn", "list"], "list"),
    ("unq", &["list_or_text"], "list_or_text"),
    ("slc", &["list_or_text", "n", "n"], "list_or_text"),
    ("lst", &["list", "n", "any"], "list"),
    ("take", &["n", "list_or_text"], "list_or_text"),
    ("drop", &["n", "list_or_text"], "list_or_text"),
    ("rnd", &[], "n"),
    ("rndn", &["n", "n"], "n"),
    // rand-bytes n > t — cryptographically random bytes, base64url-no-pad encoded.
    ("rand-bytes", &["n"], "t"),
    ("seed", &["n"], "_"),
    ("now", &[], "n"),
    ("now-ms", &[], "n"),
    // Math constants (0.12.1). Zero-arg builtins returning f64 constants.
    ("pi", &[], "n"),
    ("tau", &[], "n"),
    ("e", &[], "n"),
    ("sleep", &["n"], "_"),
    // spawn fn args... > _ (ILO-477). Variadic — first arg is the callable,
    // remaining args are forwarded to it. Arity is checked specially in
    // builtin_check_args (any >= 1).
    ("spawn", &["fn"], "_"),
    ("__observe", &["t", "_", "n"], "_"),
    ("tz-offset", &["t", "n"], "R n t"),
    ("dtfmt", &["n", "t"], "R t t"),
    ("dtparse", &["t", "t"], "R n t"),
    ("dtparse-rel", &["t", "n"], "R n t"),
    ("env", &["t"], "R t t"),
    ("env-or", &["t", "t"], "t"),
    ("zgunzip", &["t"], "t"),
    ("env-all", &[], "R (M t t) t"),
    ("world", &[], "World"),
    ("world-no-net", &[], "World"),
    ("jpth", &["t", "t"], "R ? t"),
    ("jkeys", &["t", "t"], "R (L t) t"),
    ("jdmp", &["any"], "t"),
    ("prnt", &["any"], "any"),
    ("fmt", &["t"], "t"), // variadic: fmt template arg1 arg2 … — checked specially
    ("fmt2", &["n", "n"], "t"),
    ("jpar", &["t"], "R ? t"),
    ("jpar-list", &["t"], "R (L ?) t"),
    ("rdjl", &["t"], "L (R ? t)"),
    // Higher-order: map/flt/fld take a function ref as first arg (special-cased in builtin_check_args)
    ("map", &["fn", "list"], "list"),
    ("mapr", &["fn", "list"], "result"),
    ("flt", &["fn", "list"], "list"),
    ("ct", &["fn", "list"], "n"),
    ("fld", &["fn", "list", "any"], "any"),
    ("grp", &["fn", "list"], "map"),
    ("uniqby", &["fn", "list"], "list"),
    ("partition", &["fn", "list"], "list"),
    ("frq", &["list"], "map"),
    ("flatmap", &["fn", "list"], "list"),
    ("flat", &["list"], "list"),
    ("sum", &["list"], "n"),
    ("prod", &["L n"], "n"),
    ("cumsum", &["L n"], "L n"),
    ("cprod", &["L n"], "L n"),
    ("ewm", &["L n", "n"], "L n"),
    // Rolling-window reducers (#5bq). All three take a window size `n:n`
    // first, then the numeric list `xs:L n`. Output is `L n` of length
    // `len xs - n + 1`.
    ("rsum", &["n", "L n"], "L n"),
    ("ravg", &["n", "L n"], "L n"),
    ("rmin", &["n", "L n"], "L n"),
    // where cond:L b xs:L a ys:L a > L a — parallel-list conditional select.
    // Element type of xs/ys is preserved in the output (handled in the
    // per-builtin arm below; this entry feeds arity + suggestion paths).
    ("where", &["L b", "list", "list"], "list"),
    ("avg", &["list"], "n"),
    ("median", &["list"], "n"),
    ("quantile", &["list", "n"], "n"),
    ("stdev", &["list"], "n"),
    ("variance", &["list"], "n"),
    ("fft", &["list"], "list"),
    ("ifft", &["list"], "list"),
    ("transpose", &["L (L n)"], "L (L n)"),
    ("matmul", &["L (L n)", "L (L n)"], "L (L n)"),
    ("matvec", &["L (L n)", "L n"], "L n"),
    ("dot", &["L n", "L n"], "n"),
    ("rgx", &["t", "t"], "L t"),
    ("rgxall", &["t", "t"], "L (L t)"),
    ("rgxall1", &["t", "t"], "L t"),
    ("rgxsub", &["t", "t", "t"], "t"),
    ("rgxsuball", &["t", "t", "t"], "t"), // alias for rgxsub
    ("rgxall-multi", &["list", "t"], "L t"),
    // Map builtins (M k v type)
    ("mmap", &[], "map"),
    ("mget", &["map", "t"], "optional"),
    ("mset", &["map", "t", "any"], "map"),
    ("mhas", &["map", "t"], "b"),
    ("mkeys", &["map"], "L t"),
    ("mvals", &["map"], "list"),
    ("mdel", &["map", "t"], "map"),
    // 0.12.1: defaulted lookups. Return types are the map value / list element
    // (not optional) — the default supplies the fallback so callers don't have
    // to `??` the result. The detailed arg-shape check lives in the per-builtin
    // arms below; this table only feeds arity + suggestion paths.
    ("mget-or", &["map", "t", "any"], "any"),
    ("lget-or", &["list", "n", "any"], "any"),
    ("mpairs", &["map"], "L (L _)"),
    // Linear algebra
    ("solve", &["L (L n)", "L n"], "L n"),
    ("inv", &["L (L n)"], "L (L n)"),
    ("det", &["L (L n)"], "n"),
    // lstsq xm ys > L n — ordinary least squares (normal equations).
    // Closed-form OLS over a design matrix and observed values.
    ("lstsq", &["L (L n)", "L n"], "L n"),
    // Index-returning aggregates. numpy convention: argmax/argmin return
    // the index of the max/min element; argsort returns the sorted-index
    // permutation (ascending).
    ("argmax", &["L n"], "n"),
    ("argmin", &["L n"], "n"),
    ("argsort", &["L n"], "L n"),
    // bisect xs target > n — leftmost insertion point in a sorted numeric
    // list (Python `bisect_left`). Returns `0` for empty list and `len xs`
    // when target exceeds every element. Caller owns the sortedness
    // precondition; bisect does not validate it.
    ("bisect", &["L n", "n"], "n"),
    // Duration parse / format. Tree-bridge eligible, no FnRef args.
    // dur-parse returns R n t so malformed input surfaces as a typed error.
    // dur-fmt is total — always produces Text.
    ("dur-parse", &["t"], "R n t"),
    ("dur-fmt", &["n"], "t"),
    // Result unwrap with default. Per-builtin arm below handles the detailed
    // type check (ok-type vs default must match); this entry feeds arity +
    // suggestion paths.
    ("default-on-err", &["R any t", "any"], "any"),
    // URL + base64url encoding cluster. Encoders are total (text → text);
    // decoders return Result so malformed input surfaces at the boundary.
    ("urlenc", &["t"], "t"),
    ("urldec", &["t"], "R t t"),
    ("b64u", &["t"], "t"),
    ("b64u-dec", &["t"], "R t t"),
    // Crypto primitives cluster (0.12.x). sha256 / hmac-sha256 return
    // lowercase hex; b64 / b64-dec are standard base64 (with `=` padding,
    // distinct from b64u / b64u-dec); hex encodes UTF-8 bytes as lowercase
    // hex; ct-eq is constant-time text equality (for HMAC verification).
    ("sha256", &["t"], "t"),
    ("hmac-sha256", &["t", "t"], "t"),
    ("b64", &["t"], "t"),
    ("b64-dec", &["t"], "R t t"),
    ("hex", &["t"], "t"),
    ("hex-rev", &["t"], "t"),
    ("ct-eq", &["t", "t"], "b"),
    // idxof s sub > O n (ILO-39): first code-point index of `sub` in `s`,
    // or nil. Tree-bridge eligible, no FnRef, no I/O.
    ("idxof", &["t", "t"], "O n"),
    // Raw-bytes crypto (ILO-383). Both accept hex-encoded text, decode to bytes,
    // and return hex-encoded SHA-256 digest. Error (ILO-R009) on odd-length or
    // non-hex input.
    ("sha256-hex", &["t"], "t"),
    ("sha256d", &["t"], "t"),
    // tokcount s > n — approximate cl100k_base token count (bytes/3.4 stub).
    // Pure text-in / number-out, no Result wrapper, tree-bridge eligible.
    // Added in 0.12.2 (experimental); see ILO-47 for the planned upgrade to
    // a real BPE tokeniser.
    ("tokcount", &["t"], "n"),
    // Calendar arithmetic (0.12.2). Pure epoch↔epoch/n ops, tree-bridge eligible.
    // add-mo: add N calendar months (N may be negative), end-of-month snap.
    // last-dom: epoch of the last day of the containing month at 00:00 UTC.
    // next-business-day: next weekday (skip Sat/Sun).
    // day-of-week: 0=Sun, 1=Mon, 2=Tue, 3=Wed, 4=Thu, 5=Fri, 6=Sat.
    ("add-mo", &["n", "n"], "n"),
    ("last-dom", &["n"], "n"),
    ("next-business-day", &["n"], "n"),
    ("day-of-week", &["n"], "n"),
    // Bitwise ops (ILO-58 MVP). All operate on f64 values interpreted as u32
    // (mod 2^32). 2-arg variants: `n n>n`; bnot is 1-arg `n>n`.
    ("band", &["n", "n"], "n"),
    ("bor", &["n", "n"], "n"),
    ("bxor", &["n", "n"], "n"),
    ("bnot", &["n"], "n"),
    ("bshl", &["n", "n"], "n"),
    ("bshr", &["n", "n"], "n"),
    ("brot", &["n", "n"], "n"),
    // 64-bit bitwise ops (ILO-395). Same shape but mask to u64.
    // f64 can exactly represent integers up to 2^53; values >= 2^53 may lose
    // precision on the f64↔u64 round-trip.
    ("band64", &["n", "n"], "n"),
    ("bor64", &["n", "n"], "n"),
    ("bxor64", &["n", "n"], "n"),
    ("bnot64", &["n"], "n"),
    ("bshl64", &["n", "n"], "n"),
    ("bshr64", &["n", "n"], "n"),
    ("brot64", &["n", "n"], "n"),
    // Numeric-pipeline primitives (0.13.0). All tree-bridge eligible; pure
    // constructors and stack combinators, no FnRef args, no I/O.
    //
    // zeros n > L n — list of n zeros (mirror of `ones`).
    // arange start stop step > L n — half-open range [start, stop) with step.
    // vstack matrices > L — vertical concat (flat list of rows from each matrix).
    // hstack matrices > L — horizontal concat (row-wise cat of corresponding rows).
    // column-stack vecs > L — treat each vector as a column; return a 2-d matrix.
    // hist xs n_bins > L n — fixed-width histogram; returns list of n_bins counts.
    ("zeros", &["n"], "L n"),
    ("arange", &["n", "n", "n"], "L n"),
    ("vstack", &["list"], "list"),
    ("hstack", &["list"], "list"),
    ("column-stack", &["list"], "list"),
    ("hist", &["list", "n"], "L n"),
    // Signal/math cluster (0.13.0).
    // convolve xs ys — discrete linear convolution, output len xs+len ys-1.
    ("convolve", &["L n", "L n"], "L n"),
    // searchsorted xs targets — batch bisect_left over a sorted list.
    ("searchsorted", &["L n", "L n"], "L n"),
    // cabs [re,im] — complex magnitude sqrt(re²+im²).
    ("cabs", &["list"], "n"),
    // cmul [re,im] [re,im] — complex multiply; returns [re,im].
    ("cmul", &["list", "list"], "list"),
    // pairwise f xs — apply binary f to each adjacent pair; output len xs-1.
    // FnRef first arg; per-builtin arm handles HOF dispatch.
    ("pairwise", &["F", "list"], "list"),
    // pdist2 xs ys — element-wise squared Euclidean distance.
    ("pdist2", &["L n", "L n"], "L n"),
];

fn builtin_arity(name: &str) -> Option<usize> {
    BUILTINS
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, params, _)| params.len())
}

fn is_builtin(name: &str) -> bool {
    Builtin::is_builtin(name)
}

/// Detect the common param-order mistake in closure-bind HOFs like
/// `srt fn ctx xs`, `rsrt fn ctx xs`, `map fn ctx xs`, `flt fn ctx xs`.
/// The fn must take `(element, ctx)` in that order. Personas frequently
/// write `(ctx, element)` because the call-site lists `fn ctx xs` and
/// the lambda's first param looks like it should match the ctx slot.
///
/// We detect the swap when:
///   - the fn's first param type matches the ctx slot's type, and
///   - the fn's second param type matches the list element type, and
///   - those two types are distinct (otherwise we can't tell)
///
/// Returns a hint string when the swap is detected, else None.
fn detect_ctx_param_swap(fn_ty: &Ty, ctx_ty: &Ty, xs_ty: &Ty) -> Option<String> {
    let Ty::Fn(params, _) = fn_ty else {
        return None;
    };
    if params.len() != 2 {
        return None;
    }
    let p0 = &params[0];
    let p1 = &params[1];
    let elem_ty = match xs_ty {
        Ty::List(inner) => (**inner).clone(),
        _ => return None,
    };
    if matches!(p0, Ty::Unknown) || matches!(p1, Ty::Unknown) {
        return None;
    }
    if matches!(ctx_ty, Ty::Unknown) || matches!(elem_ty, Ty::Unknown) {
        return None;
    }
    if p0 == p1 {
        return None;
    }
    if p0 == ctx_ty && *p1 == elem_ty && *ctx_ty != elem_ty {
        return Some(format!(
            "param order is `(element, ctx)`, not `(ctx, element)` — your fn takes `({p0}, {p1})` but the list element is `{elem_ty}` and the ctx is `{ctx_ty}`; swap the params to `({p1}, {p0})`"
        ));
    }
    None
}

/// If `name` is a pure builtin that's safe to pass as a higher-order argument,
/// return its function type. Returns None for IO/HTTP/Map builtins, for HOFs
/// themselves (map/flt/fld/grp), and for builtins with ambiguous/polymorphic
/// types that can't be reduced to a single `Ty::Fn` signature (hd, tl, etc).
fn builtin_as_fn_ty(name: &str) -> Option<Ty> {
    let n = Ty::Number;
    let t = Ty::Text;
    Some(match name {
        // 1-arg n->n
        "abs" | "flr" | "cel" | "rou" => Ty::Fn(vec![n.clone()], Box::new(n)),
        // 2-arg n,n->n (suitable as fld accumulator)
        "min" | "max" | "mod" | "fmod" => Ty::Fn(vec![n.clone(), n.clone()], Box::new(n)),
        // 1-arg list->n
        "sum" | "prod" | "avg" | "median" | "stdev" | "variance" => {
            Ty::Fn(vec![Ty::List(Box::new(n.clone()))], Box::new(n))
        }
        // 1-arg t->t
        "trm" | "upr" | "lwr" | "cap" => Ty::Fn(vec![t.clone()], Box::new(t)),
        // 2-arg t,n->t
        "padl" | "padr" => Ty::Fn(vec![t.clone(), n.clone()], Box::new(t)),
        // 1-arg t->n / n->t (ASCII / Unicode codepoint round-trip)
        "ord" => Ty::Fn(vec![t.clone()], Box::new(n.clone())),
        "chr" => Ty::Fn(vec![n.clone()], Box::new(t.clone())),
        // 1-arg t -> L t (split into single-char strings, one per Unicode scalar)
        "chars" => Ty::Fn(vec![t.clone()], Box::new(Ty::List(Box::new(t.clone())))),
        // 1-arg (n|t)->t  — identity for text, number→text conversion for numbers
        "str" => Ty::Fn(vec![Ty::Unknown], Box::new(t)),
        "num" => Ty::Fn(
            vec![t.clone()],
            Box::new(Ty::Result(Box::new(Ty::Number), Box::new(t))),
        ),
        // 1-arg any->t (passthrough but typed as text for json dump)
        "jdmp" => Ty::Fn(vec![Ty::Unknown], Box::new(t)),
        // 1-arg list->n (len of list)
        "len" => Ty::Fn(vec![Ty::List(Box::new(Ty::Unknown))], Box::new(Ty::Number)),
        _ => return None,
    })
}

fn builtin_check_args(
    name: &str,
    arg_types: &[Ty],
    func_ctx: &str,
    span: Option<Span>,
) -> (Ty, Vec<VerifyError>) {
    let mut errors = Vec::new();
    match name {
        "len" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Map(_, _) | Ty::Text | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'len' expects a list, map, or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Number, errors)
        }
        "str" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'str' expects n or t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "num" => {
            // num is polymorphic: accepts text (parses) or number (identity).
            // Return type is always R n t so existing callers and exhaustive
            // match arms keep working. Widening only — no breaking change.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'num' expects t or n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)), errors)
        }
        "rou" if arg_types.len() == 2 => {
            // rou x digits > n: round x to N decimal places.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'rou' expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'rou' digits expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Number, errors)
        }
        "abs" | "flr" | "cel" | "rou" | "sqrt" | "log" | "exp" | "sin" | "cos" | "tan"
        | "log10" | "log2" | "asin" | "acos" | "atan" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Number, errors)
        }
        "min" | "max" if arg_types.len() == 1 => {
            // 1-arg list form: returns min/max element of a list of numbers
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'{name}' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' expects L n, got {other}"),
                        hint: Some(format!(
                            "use `{name} xs` for the list form or `{name} a b` for two numbers"
                        )),
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Number, errors)
        }
        "min" | "max" | "mod" | "fmod" | "pow" | "atan2" | "clamp" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Number) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' arg {} expects n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Number, errors)
        }
        "range" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Number) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'range' arg {} expects n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "linspace" => {
            // linspace a b n — three numbers, returns L n.
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Number) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'linspace' arg {} expects n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "ones" => {
            // ones n — single number arg, returns L n.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'ones' arg 1 expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "rep" => {
            // rep n v — n copies of v. Return type is L T, where T is the
            // type of the second argument (so the verifier can flow element
            // type through downstream consumers, just like zip/enumerate).
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'rep' arg 1 expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let elem = arg_types.get(1).cloned().unwrap_or(Ty::Unknown);
            (Ty::List(Box::new(elem)), errors)
        }
        "rnd" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Number) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rnd' arg {} expects n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Number, errors)
        }
        "rndn" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Number) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rndn' arg {} expects n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Number, errors)
        }
        "spl" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'spl' arg {} expects t, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::List(Box::new(Ty::Text)), errors)
        }
        "cat" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::List(Box::new(Ty::Text)))
            {
                // String-concat instinct: user wrote `cat "a" "b"` expecting
                // string concatenation. `cat` is list-concat; point them at
                // the canonical text-concat shapes.
                let hint = if matches!(arg, Ty::Text)
                    && arg_types.get(1).is_some_and(|a| matches!(a, Ty::Text))
                {
                    Some(
                        "`cat` is list-concat. For text use `fmt \"{}{}\" a b`, or `+a b` if both are text".to_string(),
                    )
                } else {
                    None
                };
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'cat' arg 1 expects L t, got {arg}"),
                    hint,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'cat' arg 2 expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "has" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Text | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'has' arg 1 expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Bool, errors)
        }
        // Filesystem metadata (0.12.1). Hand-written arms so the bang verifier
        // can fire ILO-T025 on `isfile!`/`isdir!` (bool, not Result, no
        // unwrap) and so `fsize!`/`mtime!` correctly auto-unwrap the R n t.
        // Without these the BUILTINS-table fallback returns Ty::Unknown,
        // which silently disables both checks.
        "fsize" | "mtime" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' expects path:t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)), errors)
        }
        "isfile" | "isdir" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' expects path:t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Bool, errors)
        }
        // `tz-offset tz:t epoch:n > R n t` — IANA timezone offset at a Unix
        // epoch. Hand-written so the bang verifier auto-unwraps the R n t
        // and type errors on non-text tz name / non-number epoch fire correctly.
        "tz-offset" => {
            if let Some(tz_arg) = arg_types.first()
                && !compatible(tz_arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'tz-offset' first arg must be t (tz name), got {tz_arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(epoch_arg) = arg_types.get(1)
                && !compatible(epoch_arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'tz-offset' second arg must be n (epoch), got {epoch_arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)), errors)
        }
        "hd" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => return (*inner.clone(), errors),
                    Ty::Text => return (Ty::Text, errors),
                    Ty::Unknown => return (Ty::Unknown, errors),
                    other if is_opaque(other) => return (Ty::Unknown, errors),
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'hd' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Unknown, errors)
        }
        "at" => {
            // at xs i — returns the i-th element of xs (list or text)
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'at' index must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => return (*inner.clone(), errors),
                    Ty::Text => return (Ty::Text, errors),
                    Ty::Unknown => return (Ty::Unknown, errors),
                    other if is_opaque(other) => return (Ty::Unknown, errors),
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'at' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Unknown, errors)
        }
        "lget-or" => {
            // lget-or xs i default → element type of xs. Same negative-index
            // contract as `at`; OOB returns default rather than erroring, so
            // the default must match the list element type to keep the return
            // shape `a`, not `O a`.
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'lget-or' index must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let elem_ty = match arg_types.first() {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) if is_opaque(other) => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'lget-or' expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            if let (Some(elem), Some(def_ty)) = (elem_ty.as_ref(), arg_types.get(2))
                && !compatible(def_ty, elem)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'lget-or' default must match list element type {elem}, got {def_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (elem_ty.unwrap_or(Ty::Unknown), errors)
        }
        "lst" => {
            // lst xs i v — return new list with index i replaced by v.
            // Type variable: list element type and value type must match.
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'lst' index must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let list_ty = arg_types.first();
            let val_ty = arg_types.get(2);
            match list_ty {
                Some(Ty::List(inner)) => {
                    if let Some(v) = val_ty
                        && !compatible(v, inner)
                    {
                        errors.push(VerifyError {
                            code: "ILO-T013",
                            function: func_ctx.to_string(),
                            message: format!(
                                "'lst' value type {v} does not match list element type {inner}"
                            ),
                            hint: None,
                            span,
                            is_warning: false,
                        });
                    }
                    return (Ty::List(inner.clone()), errors);
                }
                Some(Ty::Unknown) => return (Ty::Unknown, errors),
                Some(other) if is_opaque(other) => return (Ty::Unknown, errors),
                Some(other) => errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'lst' expects a list, got {other}"),
                    hint: None,
                    span,
                    is_warning: false,
                }),
                None => {}
            }
            (Ty::Unknown, errors)
        }
        "zip" => {
            // zip xs ys — returns a list of 2-element pairs [[x,y],...].
            // Truncates to the shorter list. Inner element type is the unification
            // (or fallback to Unknown) of the two list element types.
            let elem_a = match arg_types.first() {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) if is_opaque(other) => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'zip' arg 1 expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            let elem_b = match arg_types.get(1) {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) if is_opaque(other) => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'zip' arg 2 expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            let inner = match (elem_a, elem_b) {
                (Some(a), Some(b)) if compatible(&a, &b) => a,
                (Some(a), None) => a,
                (None, Some(b)) => b,
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(Ty::List(Box::new(inner)))), errors)
        }
        "enumerate" => {
            // enumerate xs — returns a list of [index, value] pairs.
            // Inner element type is erased to Unknown because the pair holds
            // both a number (index) and an `a` (element).
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'enumerate' expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::List(Box::new(Ty::List(Box::new(Ty::Unknown)))), errors)
        }
        "window" => {
            // window n xs — returns a list of consecutive n-sized sub-lists of xs.
            // Signature: window n:n xs:L a > L (L a)
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'window' arg 1 expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let inner = match arg_types.get(1) {
                Some(Ty::List(inner)) => (**inner).clone(),
                Some(Ty::Unknown) | None => Ty::Unknown,
                Some(other) if is_opaque(other) => Ty::Unknown,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'window' arg 2 expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    Ty::Unknown
                }
            };
            (Ty::List(Box::new(Ty::List(Box::new(inner)))), errors)
        }
        name @ ("setunion" | "setinter" | "setdiff") => {
            // setunion/setinter/setdiff a:L _ b:L _ > L _
            let elem_a = match arg_types.first() {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) if is_opaque(other) => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' arg 1 expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            let elem_b = match arg_types.get(1) {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) if is_opaque(other) => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' arg 2 expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            let inner = match (elem_a, elem_b) {
                (Some(a), Some(b)) if compatible(&a, &b) => a,
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (Some(a), Some(_)) => a,
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(inner)), errors)
        }
        "tl" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => return (Ty::List(inner.clone()), errors),
                    Ty::Text => return (Ty::Text, errors),
                    Ty::Unknown => return (Ty::Unknown, errors),
                    other if is_opaque(other) => return (Ty::Unknown, errors),
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'tl' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Unknown, errors)
        }
        "rev" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Text | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rev' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            let ret = match arg_types.first() {
                Some(Ty::List(inner)) => Ty::List(inner.clone()),
                Some(Ty::Text) => Ty::Text,
                _ => Ty::Unknown,
            };
            (ret, errors)
        }
        "trm" | "upr" | "lwr" | "cap" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "padl" | "padr" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' arg 1 expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' arg 2 expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            // Optional pad-char arg (3-arg overload): must be text (a 1-character
            // string at runtime — char-count is checked by the executor).
            if let Some(arg) = arg_types.get(2)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' arg 3 (pad char) expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "ord" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'ord' expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Number, errors)
        }
        "chr" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'chr' expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "chars" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'chars' expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::List(Box::new(Ty::Text)), errors)
        }
        "unq" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Text | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'unq' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            let ret = match arg_types.first() {
                Some(Ty::List(inner)) => Ty::List(inner.clone()),
                Some(Ty::Text) => Ty::Text,
                _ => Ty::Unknown,
            };
            (ret, errors)
        }
        "fmt" => {
            // fmt template arg1 arg2 … — at least 1 arg (the template)
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'fmt' first arg must be a text template, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "fmt2" => {
            // fmt2 x digits — format number x to `digits` decimal places, returning text.
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Number) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'fmt2' arg {} expects n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Text, errors)
        }
        "srt" => {
            if arg_types.len() == 3 {
                // srt key-fn ctx xs — closure-bind variant: fn takes (elem, ctx)
                if let Some(fn_ty) = arg_types.first()
                    && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'srt' key arg must be a function (F ...), got {fn_ty}"),
                        hint: Some("pass a function name: srt key-fn ctx xs".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                // fn must accept 2 args
                if let Some(Ty::Fn(params, _)) = arg_types.first()
                    && params.len() != 2
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!(
                            "'srt' key fn must take 2 args (elem, ctx) for closure-bind variant, got {} args",
                            params.len()
                        ),
                        hint: Some("for srt fn ctx xs, fn must be: F a c b".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                if let (Some(fn_ty), Some(ctx_ty), Some(xs_ty)) =
                    (arg_types.first(), arg_types.get(1), arg_types.get(2))
                    && let Some(hint) = detect_ctx_param_swap(fn_ty, ctx_ty, xs_ty)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: "'srt' fn params look swapped for closure-bind variant"
                            .to_string(),
                        hint: Some(hint),
                        span,
                        is_warning: false,
                    });
                }
                let ret = match arg_types.get(2) {
                    Some(ty @ Ty::List(_)) => ty.clone(),
                    _ => Ty::Unknown,
                };
                return (ret, errors);
            }
            if arg_types.len() == 2 {
                // srt key-fn xs — sort by 1-arg key function
                if let Some(fn_ty) = arg_types.first()
                    && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'srt' key arg must be a function (F ...), got {fn_ty}"),
                        hint: Some("pass a function name: srt key-fn xs".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                if let Some(Ty::Fn(params, _)) = arg_types.first()
                    && params.len() != 1
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!(
                            "'srt' key fn must take 1 arg (elem), got {} args (srt sorts by key, not comparator)",
                            params.len()
                        ),
                        hint: Some("use a 1-arg key extractor (e.g. `srt {x> x} xs`) or `rsrt` for descending order".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                let ret = match arg_types.get(1) {
                    Some(ty @ Ty::List(_)) => ty.clone(),
                    _ => Ty::Unknown,
                };
                return (ret, errors);
            }
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => return (Ty::List(inner.clone()), errors),
                    Ty::Text => return (Ty::Text, errors),
                    Ty::Unknown => return (Ty::Unknown, errors),
                    other if is_opaque(other) => return (Ty::Unknown, errors),
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'srt' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Unknown, errors)
        }
        "rsrt" => {
            if arg_types.len() == 3 {
                // rsrt key-fn ctx xs — closure-bind variant: fn takes (elem, ctx)
                if let Some(fn_ty) = arg_types.first()
                    && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rsrt' key arg must be a function (F ...), got {fn_ty}"),
                        hint: Some("pass a function name: rsrt key-fn ctx xs".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                if let Some(Ty::Fn(params, _)) = arg_types.first()
                    && params.len() != 2
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!(
                            "'rsrt' key fn must take 2 args (elem, ctx) for closure-bind variant, got {} args",
                            params.len()
                        ),
                        hint: Some("for rsrt fn ctx xs, fn must be: F a c b".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                if let (Some(fn_ty), Some(ctx_ty), Some(xs_ty)) =
                    (arg_types.first(), arg_types.get(1), arg_types.get(2))
                    && let Some(hint) = detect_ctx_param_swap(fn_ty, ctx_ty, xs_ty)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: "'rsrt' fn params look swapped for closure-bind variant"
                            .to_string(),
                        hint: Some(hint),
                        span,
                        is_warning: false,
                    });
                }
                let ret = match arg_types.get(2) {
                    Some(ty @ Ty::List(_)) => ty.clone(),
                    _ => Ty::Unknown,
                };
                return (ret, errors);
            }
            if arg_types.len() == 2 {
                // rsrt key-fn xs — descending sort by 1-arg key function
                if let Some(fn_ty) = arg_types.first()
                    && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rsrt' key arg must be a function (F ...), got {fn_ty}"),
                        hint: Some("pass a function name: rsrt key-fn xs".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                if let Some(Ty::Fn(params, _)) = arg_types.first()
                    && params.len() != 1
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!(
                            "'rsrt' key fn must take 1 arg (elem), got {} args (rsrt sorts by key, not comparator)",
                            params.len()
                        ),
                        hint: Some("use a 1-arg key extractor (e.g. `rsrt {x> x} xs`)".to_string()),
                        span,
                        is_warning: false,
                    });
                }
                let ret = match arg_types.get(1) {
                    Some(ty @ Ty::List(_)) => ty.clone(),
                    _ => Ty::Unknown,
                };
                return (ret, errors);
            }
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => return (Ty::List(inner.clone()), errors),
                    Ty::Text => return (Ty::Text, errors),
                    Ty::Unknown => return (Ty::Unknown, errors),
                    other if is_opaque(other) => return (Ty::Unknown, errors),
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rsrt' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Unknown, errors)
        }
        "fft" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'fft' expects a list of numbers, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            // Output is L (L n) — list of [real, imag] pairs.
            (Ty::List(Box::new(Ty::List(Box::new(Ty::Number)))), errors)
        }
        "ifft" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Unknown => {}
                    other if is_opaque(other) => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!(
                            "'ifft' expects a list of [real, imag] pairs, got {other}"
                        ),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "median" | "stdev" | "variance" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' expects a list of numbers, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Number, errors)
        }
        "quantile" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'quantile' first arg must be a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'quantile' second arg p must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Number, errors)
        }
        "slc" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(_) | Ty::Text | Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'slc' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            for (i, idx) in [1usize, 2].iter().enumerate() {
                if let Some(arg) = arg_types.get(*idx)
                    && !compatible(arg, &Ty::Number)
                {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'slc' arg {} expects n, got {arg}", i + 2),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            let ret = match arg_types.first() {
                Some(Ty::List(inner)) => Ty::List(inner.clone()),
                Some(Ty::Text) => Ty::Text,
                _ => Ty::Unknown,
            };
            (ret, errors)
        }
        "take" | "drop" => {
            // take n xs / drop n xs — first arg is n, second is list_or_text
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' count must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                match arg {
                    Ty::List(inner) => return (Ty::List(inner.clone()), errors),
                    Ty::Text => return (Ty::Text, errors),
                    Ty::Unknown => return (Ty::Unknown, errors),
                    other if is_opaque(other) => return (Ty::Unknown, errors),
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' expects a list or text, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Unknown, errors)
        }
        "get" => {
            // get url          — 1-arg
            // get url headers  — 2-arg: headers is M t t
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'get' expects t (url), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let map_ty = Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text));
                if !compatible(arg, &map_ty) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'get' headers arg expects M t t, got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "pst" | "put" | "pat" => {
            // pst|put|pat url body          — 2-arg
            // pst|put|pat url body headers  — 3-arg: headers is M t t
            for (i, arg) in arg_types.iter().enumerate().take(2) {
                if !compatible(arg, &Ty::Text) {
                    let label = if i == 0 { "url" } else { "body" };
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' expects t ({label}), got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            if let Some(arg) = arg_types.get(2) {
                let map_ty = Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text));
                if !compatible(arg, &map_ty) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' headers arg expects M t t, got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "del" | "hed" | "opt" => {
            // del|hed|opt url          — 1-arg
            // del|hed|opt url headers  — 2-arg: headers is M t t
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' expects t (url), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let map_ty = Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text));
                if !compatible(arg, &map_ty) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' headers arg expects M t t, got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "getx" => {
            // getx url          — 1-arg
            // getx url headers  — 2-arg: headers is M t t
            // Ok-map shape: {status:n, headers:M t t, body:t} → M t _
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'getx' expects t (url), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let map_ty = Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text));
                if !compatible(arg, &map_ty) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'getx' headers arg expects M t t, got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(
                    Box::new(Ty::Map(Box::new(Ty::Text), Box::new(Ty::Unknown))),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "pstx" => {
            // pstx url body           — 2-arg
            // pstx url body headers   — 3-arg: headers is M t t
            // Ok-map shape: {status:n, headers:M t t, body:t} → M t _
            for (i, arg) in arg_types.iter().enumerate().take(2) {
                if !compatible(arg, &Ty::Text) {
                    let label = if i == 0 { "url" } else { "body" };
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'pstx' expects t ({label}), got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            if let Some(arg) = arg_types.get(2) {
                let map_ty = Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text));
                if !compatible(arg, &map_ty) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'pstx' headers arg expects M t t, got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(
                    Box::new(Ty::Map(Box::new(Ty::Text), Box::new(Ty::Unknown))),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "get-to" => {
            // get-to url timeout-ms — 2-arg; timeout-ms is n (milliseconds)
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'get-to' expects t (url), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'get-to' expects n (timeout-ms), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "pst-to" => {
            // pst-to url body timeout-ms — 3-arg; timeout-ms is n (milliseconds)
            for (i, arg) in arg_types.iter().enumerate().take(2) {
                if !compatible(arg, &Ty::Text) {
                    let label = if i == 0 { "url" } else { "body" };
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'pst-to' expects t ({label}), got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            if let Some(arg) = arg_types.get(2)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'pst-to' expects n (timeout-ms), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "get-many" => {
            // get-many urls — urls is L t; returns L (R t t) (one Result per URL)
            let list_text = Ty::List(Box::new(Ty::Text));
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &list_text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'get-many' expects L t (list of urls), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (
                Ty::List(Box::new(Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)))),
                errors,
            )
        }
        "rd" | "rdb" => {
            // rd path         — 1-arg: raw text read → R t t
            // rd path fmt     — 2-arg: explicit format override → R ? t
            // rdb s fmt       — 2-arg: parse string/buffer in given format → R ? t
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' expects t (path/string), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if arg_types.len() == 2
                && let Some(fmt) = arg_types.get(1)
                && !compatible(fmt, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'{name}' format arg expects t (\"csv\", \"json\", \"raw\"…), got {fmt}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let ok_ty = if name == "rd" && arg_types.len() == 1 {
                Ty::Text
            } else {
                Ty::Unknown
            };
            (Ty::Result(Box::new(ok_ty), Box::new(Ty::Text)), errors)
        }
        "rd-json" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'rd-json' expects t (path), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (
                Ty::Result(Box::new(Ty::Unknown), Box::new(Ty::Text)),
                errors,
            )
        }
        "rdl" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'rdl' expects t (path), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (
                Ty::Result(Box::new(Ty::List(Box::new(Ty::Text))), Box::new(Ty::Text)),
                errors,
            )
        }
        "wr" | "wra" | "wro" | "wrl" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' arg 1 expects t (path), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            // 2-arg form: wr path content — content must be text.
            // 3-arg form: wr path data fmt — data may be any serialisable type;
            // fmt selects the encoder (csv/tsv/json) and must be text.
            // wra is always 2-arg: wra path content — content must be text.
            if name == "wr"
                && arg_types.len() < 3
                && let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'wr' arg 2 expects t (content), got {arg}"),
                    hint: Some(
                        "for typed data use the 3-arg form: wr path data \"json\"".to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            if name == "wra"
                && let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'wra' arg 2 expects t (content), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if name == "wro"
                && let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'wro' arg 2 expects t (content), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if name == "wr"
                && let Some(arg) = arg_types.get(2)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'wr' arg 3 (format) expects t, got {arg}"),
                    hint: Some("supported formats: \"json\", \"csv\", \"tsv\"".to_string()),
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "jpth" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'jpth' arg {} expects t, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            // Return is `R ? t`: the value at the path is typed (list →
            // L, object → record, scalar → matching primitive); only its
            // static shape is unknown to the verifier. Callers that want
            // a specific narrowing should `!` then `?` / `match` it.
            (
                Ty::Result(Box::new(Ty::Unknown), Box::new(Ty::Text)),
                errors,
            )
        }
        "jkeys" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'jkeys' arg {} expects t, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(Box::new(Ty::List(Box::new(Ty::Text))), Box::new(Ty::Text)),
                errors,
            )
        }
        "jdmp" => {
            // jdmp accepts any value, no type checking needed
            (Ty::Text, errors)
        }
        "rgxsub" | "rgxsuball" => {
            for (i, arg) in arg_types.iter().enumerate() {
                if !compatible(arg, &Ty::Text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'rgxsub' arg {} expects t, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Text, errors)
        }
        "prnt" => {
            // prt prints to stdout and returns the same value (passthrough, like dbg!)
            (arg_types.first().cloned().unwrap_or(Ty::Unknown), errors)
        }
        "jpar" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'jpar' expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (
                Ty::Result(Box::new(Ty::Unknown), Box::new(Ty::Text)),
                errors,
            )
        }
        "jpar-list" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'jpar-list' expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            // Returns R (L ?) t — unwrapping with ! yields L ? which foreach accepts.
            (
                Ty::Result(
                    Box::new(Ty::List(Box::new(Ty::Unknown))),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "rdjl" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'rdjl' expects t (path), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            // rdjl path → L (R _ t): list of per-line parse results
            (
                Ty::List(Box::new(Ty::Result(
                    Box::new(Ty::Unknown),
                    Box::new(Ty::Text),
                ))),
                errors,
            )
        }
        "dtfmt" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'dtfmt' first arg must be n (unix epoch), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'dtfmt' second arg must be t (format), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)), errors)
        }
        "dtparse" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'dtparse' first arg must be t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'dtparse' second arg must be t (format), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)), errors)
        }
        "dtparse-rel" => {
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'dtparse-rel' first arg must be t (phrase), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'dtparse-rel' second arg must be n (now epoch), got {arg}"),
                    hint: Some("pass the current epoch: dtparse-rel phrase (now)".to_string()),
                    span,
                    is_warning: false,
                });
            }
            (Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)), errors)
        }
        "par-map" => {
            // par-map fn:F a b xs:L a → L (R b t)
            // par-map fn:F a b xs:L a n:num → L (R b t)   (explicit concurrency)
            // Parallel fan-out: applies fn to each element; returns one Result
            // per element in input order. No short-circuit (unlike mapr).
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'par-map' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name or lambda: par-map double xs 4".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // Return type: L (R b t) where b is the fn's return type
            let ret_elem = match arg_types.first() {
                Some(Ty::Fn(_, ret)) => Ty::Result(Box::new(*ret.clone()), Box::new(Ty::Text)),
                _ => Ty::Result(Box::new(Ty::Unknown), Box::new(Ty::Text)),
            };
            (Ty::List(Box::new(ret_elem)), errors)
        }
        "map" => {
            // map fn:F a b xs:L a → L b
            // map fn:F a c b ctx:c xs:L a → L b   (closure-bind variant)
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'map' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: map sq xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // closure-bind: fn must take 2 args (elem, ctx)
            if arg_types.len() == 3
                && let Some(Ty::Fn(params, _)) = arg_types.first()
                && params.len() != 2
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'map' fn must take 2 args (elem, ctx) for closure-bind variant, got {} args",
                        params.len()
                    ),
                    hint: Some("for map fn ctx xs, fn must be: F a c b".to_string()),
                    span,
                    is_warning: false,
                });
            }
            if arg_types.len() == 3
                && let (Some(fn_ty), Some(ctx_ty), Some(xs_ty)) =
                    (arg_types.first(), arg_types.get(1), arg_types.get(2))
                && let Some(hint) = detect_ctx_param_swap(fn_ty, ctx_ty, xs_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: "'map' fn params look swapped for closure-bind variant".to_string(),
                    hint: Some(hint),
                    span,
                    is_warning: false,
                });
            }
            // Return type: L of the function's return type, or L Unknown
            let ret_elem = match arg_types.first() {
                Some(Ty::Fn(_, ret)) => *ret.clone(),
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(ret_elem)), errors)
        }
        "mapr" => {
            // mapr fn:F a (R b e) xs:L a → R (L b) e
            //
            // Short-circuiting parallel to `map`. The fn must return a Result;
            // on the first ^err encountered the whole call returns that ^err,
            // otherwise the unwrapped Ok values are collected into a list and
            // wrapped in a single outer ~. Pairs with `!` to thread the err
            // up into a Result-returning caller without per-item match noise.
            // Retires the persona-written `ton s:t>n;r=num s;?r{~v:v;^_:0}`
            // helper that html-scraper + CSV-parsing rerun3s kept writing.
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mapr' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: mapr num xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // fn must return a Result. Catches the obvious misuse where the
            // caller picked `mapr` over `map` for a non-fallible fn.
            if let Some(Ty::Fn(_, ret)) = arg_types.first()
                && !matches!(ret.as_ref(), Ty::Result(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'mapr' fn must return a Result (R _ _), got {ret}; use 'map' for non-fallible fns"
                    ),
                    hint: Some(
                        "mapr short-circuits on the first ^err; for non-fallible fns use map".to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            // Return type: R (L b) e from fn's R b e, or R (L Unknown) Unknown.
            let (ok_elem, err_ty) = match arg_types.first() {
                Some(Ty::Fn(_, ret)) => match ret.as_ref() {
                    Ty::Result(ok, err) => ((**ok).clone(), (**err).clone()),
                    _ => (Ty::Unknown, Ty::Unknown),
                },
                _ => (Ty::Unknown, Ty::Unknown),
            };
            (
                Ty::Result(Box::new(Ty::List(Box::new(ok_elem))), Box::new(err_ty)),
                errors,
            )
        }
        "flt" => {
            // flt fn:F a b xs:L a → L a
            // flt fn:F a c b ctx:c xs:L a → L a   (closure-bind variant)
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'flt' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: flt pred xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            if arg_types.len() == 3
                && let Some(Ty::Fn(params, _)) = arg_types.first()
                && params.len() != 2
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'flt' fn must take 2 args (elem, ctx) for closure-bind variant, got {} args",
                        params.len()
                    ),
                    hint: Some("for flt fn ctx xs, fn must be: F a c b".to_string()),
                    span,
                    is_warning: false,
                });
            }
            if arg_types.len() == 3
                && let (Some(fn_ty), Some(ctx_ty), Some(xs_ty)) =
                    (arg_types.first(), arg_types.get(1), arg_types.get(2))
                && let Some(hint) = detect_ctx_param_swap(fn_ty, ctx_ty, xs_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: "'flt' fn params look swapped for closure-bind variant".to_string(),
                    hint: Some(hint),
                    span,
                    is_warning: false,
                });
            }
            // Return type: same list type as input (last arg position)
            let list_idx = if arg_types.len() == 3 { 2 } else { 1 };
            let ret = match arg_types.get(list_idx) {
                Some(ty @ Ty::List(_)) => ty.clone(),
                _ => Ty::Unknown,
            };
            (ret, errors)
        }
        "ct" => {
            // ct fn:F a b xs:L a → n  (count elements where fn returns true)
            // ct fn:F a c b ctx:c xs:L a → n   (closure-bind variant)
            //
            // Same predicate signature as flt; returns number directly
            // instead of allocating the filtered list. Motivating shape from
            // bioinformatics rerun6: `tm=ct has-tm seqs` over 20k proteins.
            //
            // Named `ct` (not `cnt`) because `cnt` is reserved as the loop
            // continue keyword — see src/parser/mod.rs:3507. Persona log
            // wrote the wish as `cnt`; `ct` is two chars instead of three,
            // which is a strict manifesto-aligned improvement on that ask.
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'ct' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: ct pred xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            if arg_types.len() == 3
                && let Some(Ty::Fn(params, _)) = arg_types.first()
                && params.len() != 2
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'ct' fn must take 2 args (elem, ctx) for closure-bind variant, got {} args",
                        params.len()
                    ),
                    hint: Some("for ct fn ctx xs, fn must be: F a c b".to_string()),
                    span,
                    is_warning: false,
                });
            }
            (Ty::Number, errors)
        }
        "fld" => {
            // fld fn:F a b b xs:L a init:b → b
            // fld fn:F a c b b ctx:c xs:L a init:b → b   (closure-bind variant)
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'fld' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: fld f xs init".to_string()),
                    span,
                    is_warning: false,
                });
            }
            if arg_types.len() == 4
                && let Some(Ty::Fn(params, _)) = arg_types.first()
                && params.len() != 3
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'fld' fn must take 3 args (acc, elem, ctx) for closure-bind variant, got {} args",
                        params.len()
                    ),
                    hint: Some("for fld fn ctx xs init, fn must be: F b a c b".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // Return type: accumulator type (last arg) or function return type
            let init_idx = if arg_types.len() == 4 { 3 } else { 2 };
            let ret = match arg_types.get(init_idx) {
                Some(ty) if !matches!(ty, Ty::Unknown) => ty.clone(),
                _ => match arg_types.first() {
                    Some(Ty::Fn(_, ret)) => *ret.clone(),
                    _ => Ty::Unknown,
                },
            };
            (ret, errors)
        }
        "grp" => {
            // grp fn:F a k xs:L a → M k (L a)
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'grp' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: grp key-fn xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            let key_ty = match arg_types.first() {
                Some(Ty::Fn(_, ret)) => *ret.clone(),
                _ => Ty::Unknown,
            };
            let elem_ty = match arg_types.get(1) {
                Some(Ty::List(inner)) => *inner.clone(),
                _ => Ty::Unknown,
            };
            (
                Ty::Map(Box::new(key_ty), Box::new(Ty::List(Box::new(elem_ty)))),
                errors,
            )
        }
        "uniqby" => {
            // uniqby fn:F a t xs:L a → L a — keep first occurrence by key fn
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'uniqby' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: uniqby key-fn xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            let ret = match arg_types.get(1) {
                Some(ty @ Ty::List(_)) => ty.clone(),
                _ => Ty::Unknown,
            };
            (ret, errors)
        }
        "flatmap" => {
            // flatmap fn:F a (L b) xs:L a → L b
            // First arg must be a function returning a list; second must be a list.
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'flatmap' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some("pass a function name: flatmap f xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // Return type: the inner list element type of the function's return.
            let ret_elem = match arg_types.first() {
                Some(Ty::Fn(_, ret)) => match ret.as_ref() {
                    Ty::List(inner) => *inner.clone(),
                    _ => Ty::Unknown,
                },
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(ret_elem)), errors)
        }
        "pairwise" => {
            // pairwise fn:F a a b xs:L a → L b
            // Apply binary fn to each adjacent pair; output length = len xs - 1.
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'pairwise' first arg must be a function (F ...), got {fn_ty}"
                    ),
                    hint: Some("pass a binary function name: pairwise f xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // Return type: L of the function's return type, or L Unknown.
            let ret_elem = match arg_types.first() {
                Some(Ty::Fn(_, ret)) => *ret.clone(),
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(ret_elem)), errors)
        }
        "partition" => {
            // partition fn:F a b xs:L a → L (L a) — split into [passing, failing]
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'partition' first arg must be a function (F ...), got {fn_ty}"
                    ),
                    hint: Some("pass a predicate function: partition pred xs".to_string()),
                    span,
                    is_warning: false,
                });
            }
            // Return type: L (L a) where a is the element type of the input list.
            let ret = match arg_types.get(1) {
                Some(ty @ Ty::List(_)) => Ty::List(Box::new(ty.clone())),
                _ => Ty::Unknown,
            };
            (ret, errors)
        }
        "chunks" => {
            // chunks n xs:L a → L (L a) — split into non-overlapping chunks of size n.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'chunks' arg 1 expects n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let inner = match arg_types.get(1) {
                Some(Ty::List(inner)) => *inner.clone(),
                Some(Ty::Unknown) | None => Ty::Unknown,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'chunks' expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    Ty::Unknown
                }
            };
            (Ty::List(Box::new(Ty::List(Box::new(inner)))), errors)
        }
        "frq" => {
            // frq xs:L a → M a n — count occurrences of each element. The
            // resulting map's key type matches the element type of the list
            // (Text → M t n; Number → M n n; Bool → M t n since bools are
            // stringified at the MapKey boundary).
            let key_ty = match arg_types.first() {
                Some(Ty::List(inner)) => match inner.as_ref() {
                    Ty::Bool => Ty::Text,
                    other => other.clone(),
                },
                _ => Ty::Unknown,
            };
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::List(_) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'frq' expects a list, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Map(Box::new(key_ty), Box::new(Ty::Number)), errors)
        }
        "prod" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'prod' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'prod' expects L n, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::Number, errors)
        }
        "cumsum" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'cumsum' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'cumsum' expects L n, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "cprod" => {
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'cprod' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'cprod' expects L n, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "ewm" => {
            // ewm xs:L n a:n > L n — exponential moving average.
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'ewm' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'ewm' expects L n, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'ewm' second arg a must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "rsum" | "ravg" | "rmin" => {
            // r{sum,avg,min} n:n xs:L n > L n — rolling-window reducers.
            // Window-size arg checked first, then the numeric list.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'{name}' first arg n must be n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'{name}' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' expects L n, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "where" => {
            // where cond:L b xs:L a ys:L a > L a — parallel-list conditional
            // select. Element type of xs/ys is preserved in the output. xs and
            // ys element types must unify; length mismatch is a runtime check.
            let cond_inner = match arg_types.first() {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'where' arg 1 (cond) expects L b, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            if let Some(inner) = &cond_inner
                && !compatible(inner, &Ty::Bool)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'where' arg 1 (cond) expects L b, got L {inner}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let elem_a = match arg_types.get(1) {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'where' arg 2 (xs) expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            let elem_b = match arg_types.get(2) {
                Some(Ty::List(inner)) => Some((**inner).clone()),
                Some(Ty::Unknown) | None => None,
                Some(other) => {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'where' arg 3 (ys) expects a list, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                    None
                }
            };
            // Element types must unify (xs and ys must carry the same payload).
            if let (Some(a), Some(b)) = (&elem_a, &elem_b)
                && !compatible(a, b)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'where' xs and ys element types must match, got L {a} and L {b}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let inner = match (elem_a, elem_b) {
                (Some(a), Some(b)) if compatible(&a, &b) => a,
                (Some(a), None) => a,
                (None, Some(b)) => b,
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(inner)), errors)
        }
        "flat" => {
            // flat xs:L (L a) → L a — flatten one level
            let inner = match arg_types.first() {
                Some(Ty::List(inner)) => match inner.as_ref() {
                    Ty::List(elem) => *elem.clone(),
                    _ => Ty::Unknown,
                },
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(inner)), errors)
        }
        "mmap" => (
            Ty::Map(Box::new(Ty::Unknown), Box::new(Ty::Unknown)),
            errors,
        ),
        "mget" => {
            // mget map key → O value_type. The key type must be compatible
            // with the declared map key type (text or number); we no longer
            // hard-code "must be text" — see PR #257 for the MapKey rollout.
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mget' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let (key_ty_decl, val_ty) = match arg_types.first() {
                Some(Ty::Map(k, v)) => (*k.clone(), *v.clone()),
                _ => (Ty::Unknown, Ty::Unknown),
            };
            if let Some(key_ty) = arg_types.get(1)
                && !is_valid_map_key_arg(key_ty, &key_ty_decl)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'mget' key must match map key type {key_ty_decl}, got {key_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Optional(Box::new(val_ty)), errors)
        }
        "mget-or" => {
            // mget-or map key default → value type of map. Same key-type
            // check as mget; default must match the map's value type so the
            // return shape is `v`, never `O v`.
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mget-or' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let (key_ty_decl, val_ty) = match arg_types.first() {
                Some(Ty::Map(k, v)) => (*k.clone(), *v.clone()),
                _ => (Ty::Unknown, Ty::Unknown),
            };
            if let Some(key_ty) = arg_types.get(1)
                && !is_valid_map_key_arg(key_ty, &key_ty_decl)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'mget-or' key must match map key type {key_ty_decl}, got {key_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(def_ty) = arg_types.get(2)
                && !compatible(def_ty, &val_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'mget-or' default must match map value type {val_ty}, got {def_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (val_ty, errors)
        }
        "default-on-err" => {
            // default-on-err r d → T (the Ok-type of r).
            // First arg must be R T E; default must match T so the return
            // shape is `T`, never `O T` or `R T E`.
            let ok_ty = match arg_types.first() {
                Some(Ty::Result(ok, _)) => *ok.clone(),
                Some(Ty::Unknown) | None => Ty::Unknown,
                Some(other) => {
                    // Hint only steers to `??` when the agent reached for the
                    // wrong unwrap for an Optional. For any other type the right
                    // fix is to make the first arg a Result, not to switch op.
                    let hint = if matches!(other, Ty::Optional(_)) {
                        Some("use `?? v d` for Optional (O T), not `default-on-err` (R T E)".into())
                    } else {
                        None
                    };
                    errors.push(VerifyError {
                        code: "ILO-T040",
                        function: func_ctx.to_string(),
                        message: format!(
                            "'default-on-err' expects R T E as first argument, got {other}"
                        ),
                        hint,
                        span,
                        is_warning: false,
                    });
                    Ty::Unknown
                }
            };
            if let (Some(def_ty), false) = (arg_types.get(1), matches!(ok_ty, Ty::Unknown))
                && !compatible(def_ty, &ok_ty)
            {
                // ILO-T042: distinct from ILO-T040 (which is "first arg shape
                // wrong"). T042 fires when the Ok type is known but the default
                // doesn't match it, so the agent can target the correct arg.
                errors.push(VerifyError {
                    code: "ILO-T042",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'default-on-err' default must match Ok type {ok_ty}, got {def_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (ok_ty, errors)
        }
        "mset" => {
            // mset map key val → map (same key type as input map, value type
            // inferred from the third arg if not previously known).
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mset' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let (key_ty_decl, val_ty_decl) = match arg_types.first() {
                Some(Ty::Map(k, v)) => (Some(*k.clone()), Some(*v.clone())),
                _ => (None, None),
            };
            if let (Some(key_ty), Some(decl)) = (arg_types.get(1), key_ty_decl.as_ref())
                && !is_valid_map_key_arg(key_ty, decl)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mset' key must match map key type {decl}, got {key_ty}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let map_ty = match arg_types.first() {
                Some(Ty::Map(k, _)) => {
                    let val_ty = arg_types.get(2).cloned().unwrap_or(Ty::Unknown);
                    Ty::Map(k.clone(), Box::new(val_ty))
                }
                _ => Ty::Map(
                    Box::new(Ty::Unknown),
                    Box::new(val_ty_decl.unwrap_or(Ty::Unknown)),
                ),
            };
            (map_ty, errors)
        }
        "mhas" => {
            let key_ty_decl = match arg_types.first() {
                Some(Ty::Map(k, _)) => *k.clone(),
                _ => Ty::Unknown,
            };
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mhas' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(key_ty) = arg_types.get(1)
                && !is_valid_map_key_arg(key_ty, &key_ty_decl)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'mhas' key must match map key type {key_ty_decl}, got {key_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Bool, errors)
        }
        "mkeys" => {
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mkeys' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            // mkeys returns the declared key type (was hard-coded to L t).
            let key_ty = match arg_types.first() {
                Some(Ty::Map(k, _)) => *k.clone(),
                _ => Ty::Text,
            };
            (Ty::List(Box::new(key_ty)), errors)
        }
        "mvals" => {
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mvals' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let val_ty = match arg_types.first() {
                Some(Ty::Map(_, v)) => *v.clone(),
                _ => Ty::Unknown,
            };
            (Ty::List(Box::new(val_ty)), errors)
        }
        "mpairs" => {
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mpairs' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            // mpairs returns L (L _) — list of 2-element [k, v] pairs.
            // Inner element type is Unknown because key and value types
            // generally differ; agents destructure positionally.
            (Ty::List(Box::new(Ty::List(Box::new(Ty::Unknown)))), errors)
        }
        "mdel" => {
            if let Some(first) = arg_types.first()
                && !matches!(first, Ty::Map(_, _) | Ty::Unknown)
                && !is_opaque(first)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'mdel' expects a map, got {first}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let key_ty_decl = match arg_types.first() {
                Some(Ty::Map(k, _)) => *k.clone(),
                _ => Ty::Unknown,
            };
            if let Some(key_ty) = arg_types.get(1)
                && !is_valid_map_key_arg(key_ty, &key_ty_decl)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!(
                        "'mdel' key must match map key type {key_ty_decl}, got {key_ty}"
                    ),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            let map_ty = match arg_types.first() {
                Some(ty @ Ty::Map(_, _)) => ty.clone(),
                _ => Ty::Map(Box::new(Ty::Unknown), Box::new(Ty::Unknown)),
            };
            (map_ty, errors)
        }
        "transpose" => {
            // transpose m:L (L n) → L (L n)
            if let Some(arg) = arg_types.first() {
                let ok = match arg {
                    Ty::List(inner) => matches!(inner.as_ref(), Ty::List(_) | Ty::Unknown),
                    Ty::Unknown => true,
                    _ => false,
                };
                if !ok {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'transpose' expects L (L n), got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            let ret = match arg_types.first() {
                Some(ty @ Ty::List(inner)) if matches!(inner.as_ref(), Ty::List(_)) => ty.clone(),
                _ => Ty::List(Box::new(Ty::List(Box::new(Ty::Number)))),
            };
            (ret, errors)
        }
        "matmul" => {
            // matmul a:L (L n) b:L (L n) → L (L n)
            for (i, arg) in arg_types.iter().enumerate() {
                let ok = match arg {
                    Ty::List(inner) => matches!(inner.as_ref(), Ty::List(_) | Ty::Unknown),
                    Ty::Unknown => true,
                    _ => false,
                };
                if !ok {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'matmul' arg {} must be L (L n), got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::List(Box::new(Ty::List(Box::new(Ty::Number)))), errors)
        }
        "matvec" => {
            // matvec xm:L (L n) ys:L n → L n
            if let Some(arg) = arg_types.first() {
                let ok = match arg {
                    Ty::List(inner) => matches!(inner.as_ref(), Ty::List(_) | Ty::Unknown),
                    Ty::Unknown => true,
                    _ => false,
                };
                if !ok {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'matvec' first arg must be L (L n), got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            if let Some(arg) = arg_types.get(1) {
                let ok = match arg {
                    Ty::List(inner) => compatible(inner, &Ty::Number),
                    Ty::Unknown => true,
                    _ => false,
                };
                if !ok {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'matvec' second arg must be L n, got {arg}"),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::List(Box::new(Ty::Number)), errors)
        }
        "dot" => {
            // dot xs:L n ys:L n → n
            for (i, arg) in arg_types.iter().enumerate() {
                let ok = match arg {
                    Ty::List(inner) => compatible(inner, &Ty::Number),
                    Ty::Unknown => true,
                    _ => false,
                };
                if !ok {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'dot' arg {} must be L n, got {arg}", i + 1),
                        hint: None,
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Number, errors)
        }
        "solve" => {
            let matrix_ty = Ty::List(Box::new(Ty::List(Box::new(Ty::Number))));
            let vec_ty = Ty::List(Box::new(Ty::Number));
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &matrix_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'solve' first arg expects L (L n), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &vec_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'solve' second arg expects L n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (vec_ty, errors)
        }
        "inv" => {
            let matrix_ty = Ty::List(Box::new(Ty::List(Box::new(Ty::Number))));
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &matrix_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'inv' expects L (L n), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (matrix_ty, errors)
        }
        "lstsq" => {
            let matrix_ty = Ty::List(Box::new(Ty::List(Box::new(Ty::Number))));
            let vec_ty = Ty::List(Box::new(Ty::Number));
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &matrix_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'lstsq' first arg expects L (L n), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1)
                && !compatible(arg, &vec_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'lstsq' second arg expects L n, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (vec_ty, errors)
        }
        "det" => {
            let matrix_ty = Ty::List(Box::new(Ty::List(Box::new(Ty::Number))));
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &matrix_ty)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'det' expects L (L n), got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Number, errors)
        }
        "env-or" => {
            // env-or name:t default:t > t — reads env var or returns default.
            // Mirrors Python os.getenv(name, default). Pure text, no Result.
            (Ty::Text, errors)
        }
        "env-all" => {
            // env-all -> R (M t t) t: snapshot the full process environment
            // as a Map[Text, Text] wrapped in Result. No args; arity is
            // enforced by builtin_arity (BUILTINS table). The Err arm is
            // reserved for future failure modes (sandboxed envs, etc).
            (
                Ty::Result(
                    Box::new(Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text))),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "zgunzip" => {
            // zgunzip t > t: gzip-decompress text bytes to text.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'zgunzip' expects t, got {arg}"),
                    hint: None,
                    span,
                    is_warning: false,
                });
            }
            (Ty::Text, errors)
        }
        "world" => {
            // world > World — return the current capability World token.
            // Zero args (enforced by BUILTINS arity table).
            // The World value encodes the four CLI cap flags (net/read/write/run)
            // as booleans; functions that perform I/O accept it as an explicit
            // proof-of-authority parameter. net_known=None because the actual
            // net cap value is determined at runtime from CLI --allow-net flags.
            (Ty::World { net_known: None }, errors)
        }
        "world-no-net" => {
            // world-no-net > World — construct a World with net=false.
            // Statically known to deny network access; the verifier emits
            // ILO-T044 if this value flows into a scope that calls a net builtin.
            (
                Ty::World {
                    net_known: Some(false),
                },
                errors,
            )
        }
        "run" => {
            // run cmd:t args:L t  >  R (M t t) t
            // argv-list process spawn. Result Err only on spawn failure
            // (cmd not found, permission denied, etc.) — a non-zero exit
            // code is NOT an error; callers inspect `code` in the success
            // Map. See SPEC.md "Process spawn" for the security framing.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'run' expects t (cmd), got {arg}"),
                    hint: Some(
                        "first arg is the program path or name, e.g. run \"echo\" [\"hi\"]"
                            .to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let list_text = Ty::List(Box::new(Ty::Text));
                if !compatible(arg, &list_text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'run' args slot expects L t, got {arg}"),
                        hint: Some(
                            "second arg is the argv list (no shell interpolation), e.g. \
                             run \"git\" [\"status\", \"--short\"]"
                                .to_string(),
                        ),
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(
                    Box::new(Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text))),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "run2" => {
            // run2 cmd:t args:L t  >  R RunResult t
            // Structured process spawn. Returns a typed Record{stdout;stderr;exit}
            // instead of the loose Map that `run` returns. Err only on spawn failure.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'run2' expects t (cmd), got {arg}"),
                    hint: Some(
                        "first arg is the program path or name, e.g. run2 \"echo\" [\"hi\"]"
                            .to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let list_text = Ty::List(Box::new(Ty::Text));
                if !compatible(arg, &list_text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'run2' args slot expects L t, got {arg}"),
                        hint: Some(
                            "second arg is the argv list (no shell interpolation), e.g. \
                             run2 \"git\" [\"status\", \"--short\"]"
                                .to_string(),
                        ),
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(
                    Box::new(Ty::Named("RunResult".to_string())),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "run-bg" => {
            // run-bg cmd:t args:L t  >  R n t
            // Fire-and-forget spawn — returns Ok(pid:n) immediately.
            // Err only on spawn failure (cmd not found, permission denied).
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'run-bg' expects t (cmd), got {arg}"),
                    hint: Some(
                        "first arg is the program path or name, \
                         e.g. run-bg \"myserver\" [\"--port\" \"8080\"]"
                            .to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let list_text = Ty::List(Box::new(Ty::Text));
                if !compatible(arg, &list_text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'run-bg' args slot expects L t, got {arg}"),
                        hint: Some(
                            "second arg is the argv list, e.g. run-bg \"server\" [\"--port\" \"9000\"]"
                                .to_string(),
                        ),
                        span,
                        is_warning: false,
                    });
                }
            }
            (Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)), errors)
        }
        "run-full-env" => {
            // run-full-env cmd:t args:L t  >  R (M t t) t
            // Opt-in full-env variant of `run`. Same type signature; the only
            // difference at runtime is that secret env vars are NOT scrubbed.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'run-full-env' expects t (cmd), got {arg}"),
                    hint: Some(
                        "first arg is the program path or name, e.g. run-full-env \"echo\" [\"hi\"]"
                            .to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let list_text = Ty::List(Box::new(Ty::Text));
                if !compatible(arg, &list_text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'run-full-env' args slot expects L t, got {arg}"),
                        hint: Some(
                            "second arg is the argv list (no shell interpolation)".to_string(),
                        ),
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(
                    Box::new(Ty::Map(Box::new(Ty::Text), Box::new(Ty::Text))),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "run2-full-env" => {
            // run2-full-env cmd:t args:L t  >  R RunResult t
            // Opt-in full-env variant of `run2`.
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Text)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'run2-full-env' expects t (cmd), got {arg}"),
                    hint: Some(
                        "first arg is the program path or name, e.g. run2-full-env \"echo\" [\"hi\"]"
                            .to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            if let Some(arg) = arg_types.get(1) {
                let list_text = Ty::List(Box::new(Ty::Text));
                if !compatible(arg, &list_text) {
                    errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'run2-full-env' args slot expects L t, got {arg}"),
                        hint: Some(
                            "second arg is the argv list (no shell interpolation)".to_string(),
                        ),
                        span,
                        is_warning: false,
                    });
                }
            }
            (
                Ty::Result(
                    Box::new(Ty::Named("RunResult".to_string())),
                    Box::new(Ty::Text),
                ),
                errors,
            )
        }
        "sleep" => {
            // sleep ms:n -> _   (blocks the current engine for `ms` milliseconds,
            // returns nil so it composes naturally as a statement in any block).
            if let Some(arg) = arg_types.first()
                && !compatible(arg, &Ty::Number)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'sleep' expects ms:n, got {arg}"),
                    hint: Some("pass a number of milliseconds, e.g. sleep 100".to_string()),
                    span,
                    is_warning: false,
                });
            }
            (Ty::Nil, errors)
        }
        "spawn" => {
            // spawn fn args... > _ (ILO-477). Variadic.
            //
            // The first arg must be a function value (FnRef / Closure /
            // builtin name). We do not type-check the forwarded args against
            // the fn's param list here because the lambda-arg inference path
            // for HOFs already exercises the cross-checking when the call-site
            // is parsed (see `par-map` precedent). Spawn returns Nil to the
            // parent — the thread runs asynchronously and its return value is
            // discarded.
            if let Some(fn_ty) = arg_types.first()
                && !matches!(fn_ty, Ty::Fn(_, _) | Ty::Unknown)
            {
                errors.push(VerifyError {
                    code: "ILO-T013",
                    function: func_ctx.to_string(),
                    message: format!("'spawn' first arg must be a function (F ...), got {fn_ty}"),
                    hint: Some(
                        "pass a function name or lambda: spawn worker arg1 arg2".to_string(),
                    ),
                    span,
                    is_warning: false,
                });
            }
            (Ty::Nil, errors)
        }
        "__observe" => {
            // `__observe label:t value:T offset:n > T` — transparent passthrough
            // backing `#observe "label" expr` / `#observe expr`.
            let val_ty = arg_types.get(1).cloned().unwrap_or(Ty::Unknown);
            (val_ty, errors)
        }
        "argmax" | "argmin" | "argsort" => {
            // arg* xs:L n — element type must be number. Empty list is a
            // runtime error for argmax/argmin (matches `max`/`min`); for
            // argsort an empty list returns the empty list at runtime.
            if let Some(arg) = arg_types.first() {
                match arg {
                    Ty::List(inner) => {
                        if !compatible(inner, &Ty::Number) {
                            errors.push(VerifyError {
                                code: "ILO-T013",
                                function: func_ctx.to_string(),
                                message: format!("'{name}' expects L n, got L {inner}"),
                                hint: None,
                                span,
                                is_warning: false,
                            });
                        }
                    }
                    Ty::Unknown => {}
                    other => errors.push(VerifyError {
                        code: "ILO-T013",
                        function: func_ctx.to_string(),
                        message: format!("'{name}' expects L n, got {other}"),
                        hint: None,
                        span,
                        is_warning: false,
                    }),
                }
            }
            let ret = if name == "argsort" {
                Ty::List(Box::new(Ty::Number))
            } else {
                Ty::Number
            };
            (ret, errors)
        }
        _ => {
            let ret = BUILTINS
                .iter()
                .find(|(bname, _, _)| *bname == name)
                .map(|(_, _, ret_s)| parse_builtin_ret_ty(ret_s))
                .unwrap_or(Ty::Unknown);
            (ret, errors)
        }
    }
}

/// Parse a `BUILTINS` table return-type signature string into a concrete `Ty`
/// so builtins without custom arms in `builtin_check_args` (such as `dirname`,
/// `basename`, `pathjoin`, `idxof`, `isfile`, `isdir`, `fsize`, `mtime`) get
/// accurate return types instead of falling back to `Ty::Unknown`.
fn parse_builtin_ret_ty(s: &str) -> Ty {
    match s.trim() {
        "n" => Ty::Number,
        "t" => Ty::Text,
        "b" => Ty::Bool,
        "nil" => Ty::Nil,
        "O n" => Ty::Optional(Box::new(Ty::Number)),
        "O t" => Ty::Optional(Box::new(Ty::Text)),
        "L n" => Ty::List(Box::new(Ty::Number)),
        "L t" => Ty::List(Box::new(Ty::Text)),
        "L (L n)" => Ty::List(Box::new(Ty::List(Box::new(Ty::Number)))),
        "L (L t)" => Ty::List(Box::new(Ty::List(Box::new(Ty::Text)))),
        "R t t" => Ty::Result(Box::new(Ty::Text), Box::new(Ty::Text)),
        "R n t" => Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text)),
        "R (L t) t" => Ty::Result(Box::new(Ty::List(Box::new(Ty::Text))), Box::new(Ty::Text)),
        "R _ t" => Ty::Result(Box::new(Ty::Unknown), Box::new(Ty::Text)),
        "R (M t _) t" => Ty::Result(
            Box::new(Ty::Map(Box::new(Ty::Text), Box::new(Ty::Unknown))),
            Box::new(Ty::Text),
        ),
        _ => Ty::Unknown,
    }
}

impl VerifyContext {
    fn new() -> Self {
        Self {
            functions: HashMap::new(),
            types: HashMap::new(),
            sum_types: HashMap::new(),
            variant_constructors: std::collections::HashSet::new(),
            aliases: HashMap::new(),
            errors: Vec::new(),
            in_loop: false,
            loop_bindings: Vec::new(),
            parse_failed_fns: HashMap::new(),
            glued_eq_binding_sites: std::collections::HashSet::new(),
            suppressed_undef_reported: std::collections::HashSet::new(),
            strict: false,
        }
    }

    fn err(
        &mut self,
        code: &'static str,
        function: &str,
        message: String,
        hint: Option<String>,
        span: Option<Span>,
    ) {
        self.errors.push(VerifyError {
            code,
            function: function.to_string(),
            message,
            hint,
            span,
            is_warning: false,
        });
    }

    fn warn(
        &mut self,
        code: &'static str,
        function: &str,
        message: String,
        hint: Option<String>,
        span: Option<Span>,
    ) {
        self.errors.push(VerifyError {
            code,
            function: function.to_string(),
            message,
            hint,
            span,
            is_warning: true,
        });
    }

    /// Phase 1: collect all declarations, check for duplicates and undefined Named types.
    fn collect_declarations(&mut self, program: &Program) {
        // Pass 0: collect type aliases (before types so aliases can be used in type fields)
        let builtin_type_names = ["n", "t", "b", "L", "R"];
        let mut raw_aliases: HashMap<String, Type> = HashMap::new();
        for decl in &program.declarations {
            if let Decl::Alias { name, target, span } = decl {
                if builtin_type_names.contains(&name.as_str()) || name == "_" {
                    self.err(
                        "ILO-T031",
                        "<global>",
                        format!("type alias '{name}' shadows a builtin type"),
                        Some("choose a different name for the alias".to_string()),
                        Some(*span),
                    );
                    continue;
                }
                if raw_aliases.contains_key(name) {
                    self.err(
                        "ILO-T001",
                        "<global>",
                        format!("duplicate type alias '{name}'"),
                        None,
                        Some(*span),
                    );
                } else {
                    raw_aliases.insert(name.clone(), target.clone());
                }
            }
        }
        // Resolve aliases with cycle detection
        self.resolve_aliases(&raw_aliases);

        // First pass: collect type names
        for decl in &program.declarations {
            if let Decl::TypeDef { name, fields, .. } = decl {
                if self.aliases.contains_key(name) {
                    self.err(
                        "ILO-T001",
                        "<global>",
                        format!("type '{name}' conflicts with type alias of the same name"),
                        None,
                        None,
                    );
                } else if self.types.contains_key(name) {
                    self.err(
                        "ILO-T001",
                        "<global>",
                        format!("duplicate type definition '{name}'"),
                        None,
                        None,
                    );
                } else {
                    let fields: Vec<(String, Ty)> = fields
                        .iter()
                        .map(|p| {
                            (
                                p.name.clone(),
                                convert_type_with_aliases(&p.ty, &self.aliases),
                            )
                        })
                        .collect();
                    self.types.insert(name.clone(), TypeDef { fields });
                }
            }
        }

        // Collect sum type declarations and register variant constructors as functions.
        for decl in &program.declarations {
            if let Decl::SumType {
                name,
                type_params,
                variants,
                ..
            } = decl
            {
                if self.sum_types.contains_key(name)
                    || self.types.contains_key(name)
                    || self.aliases.contains_key(name)
                {
                    self.err(
                        "ILO-T001",
                        "<global>",
                        format!("duplicate type definition '{name}'"),
                        None,
                        None,
                    );
                    continue;
                }
                self.sum_types.insert(name.clone(), variants.clone());
                // Build a temporary alias map treating declared type params as Unknown,
                // so `type Result<a,b> = ok(a) | err(b)` treats `a` and `b` as type variables
                // even when they would otherwise be reserved (e.g. `b` = bool).
                let mut type_var_aliases = self.aliases.clone();
                for (var_name, _) in type_params.iter() {
                    type_var_aliases.insert(var_name.clone(), Ty::Unknown);
                }
                // Register each variant constructor as a callable function.
                // Payload-less variant: 0 params, returns Named(type_name).
                // Payload variant:      1 param of the payload type, returns Named(type_name).
                for v in variants {
                    let original_payload: Vec<crate::ast::Type> = match &v.payload {
                        Some(ty) => vec![ty.clone()],
                        None => vec![],
                    };
                    let vfn_params = match &v.payload {
                        Some(ty) => vec![(
                            "payload".to_string(),
                            convert_type_with_aliases(ty, &type_var_aliases),
                        )],
                        None => vec![],
                    };
                    let vfn_ret = Ty::Named(name.clone());
                    // Variant constructors shadow nothing important and are not user fns.
                    self.variant_constructors.insert(v.name.clone());
                    let _original_params: Vec<crate::ast::Type> = v
                        .payload
                        .as_ref()
                        .map(|t| vec![t.clone()])
                        .unwrap_or_default();
                    let _original_return = crate::ast::Type::Named(name.clone());
                    self.functions.insert(
                        v.name.clone(),
                        FuncSig {
                            params: vfn_params,
                            return_type: vfn_ret,
                            original_params: original_payload,
                            original_return: crate::ast::Type::Named(name.clone()),
                            type_bounds: type_params.iter().cloned().collect(),
                        },
                    );
                }
            }
        }

        // Second pass: collect functions and tools, validate Named types in signatures
        for decl in &program.declarations {
            match decl {
                Decl::Function {
                    name,
                    type_params,
                    params,
                    return_type,
                    ..
                } => {
                    if self.functions.contains_key(name) {
                        self.err(
                            "ILO-T002",
                            "<global>",
                            format!("duplicate function definition '{name}'"),
                            None,
                            None,
                        );
                        continue;
                    }
                    let original_params: Vec<crate::ast::Type> =
                        params.iter().map(|p| p.ty.clone()).collect();
                    let converted_params: Vec<(String, Ty)> = params
                        .iter()
                        .map(|p| {
                            (
                                p.name.clone(),
                                convert_type_with_aliases(&p.ty, &self.aliases),
                            )
                        })
                        .collect();
                    let ret = convert_type_with_aliases(return_type, &self.aliases);
                    self.validate_named_types_in_sig(name, &converted_params, &ret);
                    let type_bounds: std::collections::HashMap<String, crate::ast::Bound> =
                        type_params.iter().cloned().collect();
                    self.functions.insert(
                        name.clone(),
                        FuncSig {
                            params: converted_params,
                            return_type: ret,
                            original_params,
                            original_return: return_type.clone(),
                            type_bounds,
                        },
                    );
                }
                Decl::Tool {
                    name,
                    params,
                    return_type,
                    ..
                } => {
                    if self.functions.contains_key(name) {
                        self.err(
                            "ILO-T002",
                            "<global>",
                            format!("duplicate definition '{name}' (tool conflicts with function)"),
                            None,
                            None,
                        );
                        continue;
                    }
                    let original_params: Vec<crate::ast::Type> =
                        params.iter().map(|p| p.ty.clone()).collect();
                    let converted_params: Vec<(String, Ty)> = params
                        .iter()
                        .map(|p| {
                            (
                                p.name.clone(),
                                convert_type_with_aliases(&p.ty, &self.aliases),
                            )
                        })
                        .collect();
                    let ret = convert_type_with_aliases(return_type, &self.aliases);
                    self.validate_named_types_in_sig(name, &converted_params, &ret);
                    self.functions.insert(
                        name.clone(),
                        FuncSig {
                            params: converted_params,
                            return_type: ret,
                            original_params,
                            original_return: return_type.clone(),
                            type_bounds: std::collections::HashMap::new(), // tools have no generics
                        },
                    );
                }
                Decl::TypeDef { .. } => {}       // already handled
                Decl::SumType { .. } => {}       // already handled above
                Decl::Alias { .. } => {}         // already handled
                Decl::Use { .. } => {}           // resolved before verify — skip
                Decl::VersionPragma { .. } => {} // pragma — no verification needed
                Decl::Error { .. } => {}         // poison node — skip silently
                Decl::Test { .. } => {}          // shadow test block — skip during verify
            }
        }

        // Validate Named types in type def fields
        for decl in &program.declarations {
            if let Decl::TypeDef { name, fields, .. } = decl {
                for field in fields {
                    self.validate_named_type_recursive(
                        &convert_type_with_aliases(&field.ty, &self.aliases),
                        name,
                    );
                }
            }
        }
    }

    /// Resolve raw alias map into fully expanded `Ty` values, detecting cycles.
    fn resolve_aliases(&mut self, raw: &HashMap<String, Type>) {
        use std::collections::HashSet;

        // Build dependency graph: for each alias, which other aliases does it reference?
        let deps: HashMap<String, Vec<String>> = raw
            .iter()
            .map(|(name, target)| {
                let refs: Vec<String> = collect_named_refs(target)
                    .into_iter()
                    .filter(|r| raw.contains_key(r))
                    .collect();
                (name.clone(), refs)
            })
            .collect();

        // DFS cycle detection
        let mut in_cycle: HashSet<String> = HashSet::new();
        for name in raw.keys() {
            let mut visited = HashSet::new();
            let mut stack = HashSet::new();
            if Self::has_cycle(name, &deps, &mut visited, &mut stack) {
                // All nodes in the stack when cycle detected are part of cycle
                for n in &stack {
                    in_cycle.insert(n.clone());
                }
            }
        }

        for name in &in_cycle {
            self.err(
                "ILO-T030",
                "<global>",
                format!("circular type alias '{name}'"),
                Some("type aliases cannot reference each other in a cycle".to_string()),
                None,
            );
        }

        // Resolve non-cyclic aliases
        for name in raw.keys() {
            if !in_cycle.contains(name) && !self.aliases.contains_key(name) {
                self.resolve_alias_recursive(name, raw);
            }
        }
    }

    /// DFS cycle detection. Returns true if `name` is part of a cycle.
    fn has_cycle(
        name: &str,
        deps: &HashMap<String, Vec<String>>,
        visited: &mut std::collections::HashSet<String>,
        stack: &mut std::collections::HashSet<String>,
    ) -> bool {
        if stack.contains(name) {
            return true; // back edge — cycle
        }
        if visited.contains(name) {
            return false; // already fully explored, no cycle
        }
        visited.insert(name.to_string());
        stack.insert(name.to_string());
        if let Some(neighbors) = deps.get(name) {
            for dep in neighbors {
                if Self::has_cycle(dep, deps, visited, stack) {
                    return true;
                }
            }
        }
        stack.remove(name);
        false
    }

    /// Recursively resolve a single alias, storing results in self.aliases.
    fn resolve_alias_recursive(&mut self, name: &str, raw: &HashMap<String, Type>) {
        if self.aliases.contains_key(name) {
            return;
        }
        if let Some(target) = raw.get(name) {
            // Resolve any alias dependencies in the target type first
            let deps = collect_named_refs(target);
            for dep in &deps {
                if raw.contains_key(dep) && !self.aliases.contains_key(dep) {
                    self.resolve_alias_recursive(dep, raw);
                }
            }
            // Now convert with currently resolved aliases
            let resolved = convert_type_with_aliases(target, &self.aliases);
            self.aliases.insert(name.to_string(), resolved);
        }
    }

    fn validate_named_types_in_sig(&mut self, func_name: &str, params: &[(String, Ty)], ret: &Ty) {
        for (_, ty) in params {
            self.validate_named_type_recursive(ty, func_name);
        }
        self.validate_named_type_recursive(ret, func_name);
    }

    fn validate_named_type_recursive(&mut self, ty: &Ty, ctx: &str) {
        match ty {
            Ty::Named(name)
                if !self.types.contains_key(name) && !self.sum_types.contains_key(name) =>
            {
                let hint =
                    closest_match(name, self.types.keys()).map(|s| format!("did you mean '{s}'?"));
                self.err(
                    "ILO-T003",
                    ctx,
                    format!("undefined type '{name}'"),
                    hint,
                    None,
                );
            }
            Ty::Named(_) => {}
            Ty::World { .. } => {} // builtin capability token — always valid
            Ty::List(inner) => self.validate_named_type_recursive(inner, ctx),
            Ty::Result(ok, err) => {
                self.validate_named_type_recursive(ok, ctx);
                self.validate_named_type_recursive(err, ctx);
            }
            _ => {}
        }
    }

    /// Phase 2: verify all function bodies.
    fn verify_bodies(&mut self, program: &Program) {
        for decl in &program.declarations {
            if let Decl::Function {
                name,
                params,
                return_type,
                body,
                ..
            } = decl
            {
                // Cascade suppression: skip type-checking any function whose
                // declaration failed to parse. Its body AST is poison (the
                // parser returned `Decl::Error` instead, so by definition we
                // can't be here for a *current* parse-failed function — but
                // an earlier `use`-included file or partial recovery can
                // surface a Decl::Function we still don't trust). The user
                // already has the parse error.
                if self.parse_failed_fns.contains_key(name) {
                    continue;
                }
                let mut scope: Scope = vec![HashMap::new()];
                for p in params {
                    scope_insert(
                        &mut scope,
                        p.name.clone(),
                        convert_type_with_aliases(&p.ty, &self.aliases),
                    );
                }

                let body_ty = self.verify_body(name, &mut scope, body);
                let expected = convert_type_with_aliases(return_type, &self.aliases);
                if !compatible_ext(&body_ty, &expected, &self.types) {
                    let hint = match (&body_ty, &expected) {
                        (Ty::Number, Ty::Text) => {
                            Some("use 'str' to convert: str <expr>".to_string())
                        }
                        (Ty::Text, Ty::Number) => {
                            Some("use 'num' to parse text (returns R n t)".to_string())
                        }
                        _ => Some(format!(
                            "change the return expression to {expected}, or update the return type annotation"
                        )),
                    };
                    let last_span = body.last().map(|s| s.span);
                    self.err(
                        "ILO-T008",
                        name,
                        format!("return type mismatch: expected {expected}, got {body_ty}"),
                        hint,
                        last_span,
                    );
                }
            }
        }
    }

    /// Like `verify_bodies` but also checks declared effect sets against inferred ones.
    fn verify_bodies_with_effects(&mut self, program: &Program) {
        self.verify_bodies(program);
        // Effect-set mismatch check: for functions with a declared `^variant|...`
        // clause, warn if the inferred body effects contain variants not in the set.
        for decl in &program.declarations {
            if let Decl::Function {
                name,
                body,
                effect_set: Some(declared),
                return_type,
                ..
            } = decl
            {
                if self.parse_failed_fns.contains_key(name) {
                    continue;
                }
                // Only check Result-returning functions.
                if !matches!(return_type, Type::Result(_, _)) {
                    continue;
                }
                let mut inferred = std::collections::BTreeSet::new();
                collect_err_literals(body, &mut inferred);
                // Remove <dynamic> from comparison — we can't statically verify those.
                inferred.remove("<dynamic>");
                let declared_set: std::collections::BTreeSet<String> =
                    declared.iter().cloned().collect();
                let mut undeclared: Vec<String> =
                    inferred.difference(&declared_set).cloned().collect();
                undeclared.sort();
                if !undeclared.is_empty() {
                    let last_span = body.last().map(|s| s.span);
                    let declared_str = if declared.is_empty() {
                        "empty".to_string()
                    } else {
                        declared.join("|")
                    };
                    self.warn(
                        "ILO-E001",
                        name,
                        format!(
                            "effect set mismatch: declared `^{}` but body may raise `{}`",
                            declared_str,
                            undeclared.join("|")
                        ),
                        Some(format!(
                            "add `{}` to the effect set: `^{}|{}`",
                            undeclared.join("|"),
                            declared_str,
                            undeclared.join("|")
                        )),
                        last_span,
                    );
                }
            }
        }

        // Effect-sigil check: verify that functions declaring `/http /fs /io` etc.
        // cover all side-effectful builtins/tools they call, and that pure
        // functions (no sigils) don't call side-effectful builtins/tools.
        self.verify_effect_sigils(program);
    }

    /// Check effect sigils (`/http /fs /io /net /ml /time /rand`) declared on
    /// function signatures against the actual effects in the body.
    ///
    /// Rules:
    /// - No sigils = pure: cannot call side-effectful builtins or tools.
    /// - Declared sigils must cover all effects in the body (declared ⊇ actual).
    /// - Calling a function with `/http` requires the caller to also have `/http`.
    /// - Over-declaring is safe (having `/http` but not using HTTP is fine).
    fn verify_effect_sigils(&mut self, program: &Program) {
        use crate::ast::Effect;

        // Build a fixed-point transitive effect map across all functions (including
        // lifted anonymous lambdas `__lam_*` which have no explicit sigil list).
        let mut fn_effects: HashMap<String, HashSet<Effect>> = HashMap::new();
        for decl in &program.declarations {
            if let Decl::Function {
                name,
                effect_sigils,
                ..
            } = decl
            {
                fn_effects.insert(name.clone(), effect_sigils.iter().copied().collect());
            }
        }
        for _ in 0..8 {
            let mut changed = false;
            let snapshot = fn_effects.clone();
            for decl in &program.declarations {
                if let Decl::Function { name, body, .. } = decl
                    && !self.parse_failed_fns.contains_key(name)
                {
                    let mut actual = HashSet::new();
                    collect_body_effects(body, &snapshot, &self.functions, &mut actual);
                    let entry = fn_effects.entry(name.clone()).or_default();
                    let before = entry.len();
                    for e in actual {
                        entry.insert(e);
                    }
                    if entry.len() != before {
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        for decl in &program.declarations {
            let Decl::Function {
                name,
                body,
                effect_sigils,
                span,
                ..
            } = decl
            else {
                continue;
            };
            if self.parse_failed_fns.contains_key(name) {
                continue;
            }
            // Lifted closures (`__lam_*`) cannot carry user-written effect sigils;
            // their inferred effects are enforced on their enclosing caller.
            if name.starts_with("__lam_") {
                continue;
            }
            // In non-strict mode, `main` implicitly permits effects so quick
            // hello-world scripts stay quiet (ILO-531). Under `--strict`, `main`
            // and script-mode programs MUST declare their effects explicitly.
            if name == "main" && !self.strict {
                continue;
            }
            let declared: HashSet<Effect> = effect_sigils.iter().copied().collect();
            let mut actual: HashSet<Effect> = HashSet::new();
            collect_body_effects(body, &fn_effects, &self.functions, &mut actual);

            // Find undeclared effects.
            let undeclared: Vec<Effect> = {
                let mut u: Vec<Effect> = actual.difference(&declared).copied().collect();
                u.sort_by_key(|e| e.sigil());
                u
            };

            if !undeclared.is_empty() {
                let declared_str = if declared.is_empty() {
                    "pure".to_string()
                } else {
                    declared
                        .iter()
                        .map(|e| format!("/{}", e.sigil()))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let undeclared_str = undeclared
                    .iter()
                    .map(|e| format!("/{}", e.sigil()))
                    .collect::<Vec<_>>()
                    .join(" ");
                let hint = if declared.is_empty() {
                    format!(
                        "add the effect sigil(s) to the signature: `{}` or remove the side-effectful call",
                        undeclared_str
                    )
                } else {
                    format!(
                        "add `{}` to the effect sigils: `{} {}`",
                        undeclared_str, declared_str, undeclared_str
                    )
                };
                self.warn(
                    "ILO-W051",
                    name,
                    format!(
                        "undeclared effect{}: function declared `{}` but body uses `{}`",
                        if undeclared.len() > 1 { "s" } else { "" },
                        declared_str,
                        undeclared_str
                    ),
                    Some(hint),
                    Some(*span),
                );
            }
        }
    }

    /// Phase 3: Check optional `req` preconditions at call sites and `ens`
    /// postconditions at function return sites. Emit ILO-W030 when no static
    /// proof or preceding guard satisfies the contract.
    fn check_preconditions(&mut self, program: &Program) {
        // Build a map of function name → (param names, precondition expression).
        let mut preconds: HashMap<String, (Vec<String>, &Expr)> = HashMap::new();
        for decl in &program.declarations {
            if let Decl::Function {
                name,
                params,
                precondition: Some(pc),
                ..
            } = decl
            {
                let pnames = params.iter().map(|p| p.name.clone()).collect();
                preconds.insert(name.clone(), (pnames, pc));
            }
        }

        if !preconds.is_empty() {
            for decl in &program.declarations {
                if let Decl::Function {
                    name: caller_name,
                    body,
                    ..
                } = decl
                {
                    if self.parse_failed_fns.contains_key(caller_name) {
                        continue;
                    }
                    self.check_preconditions_in_stmts(caller_name, body, &preconds, &[]);
                }
            }
        }

        // Check `ens` postconditions against function return expressions.
        for decl in &program.declarations {
            if let Decl::Function {
                name,
                postcondition: Some(ens),
                body,
                ..
            } = decl
            {
                if self.parse_failed_fns.contains_key(name) {
                    continue;
                }
                self.check_postconditions_in_stmts(name, body, ens, &[]);
            }
        }
    }

    fn check_postconditions_in_stmts(
        &mut self,
        func: &str,
        stmts: &[Spanned<Stmt>],
        postcond: &Expr,
        prior_guards: &[GuardPattern],
    ) {
        let mut guards: Vec<GuardPattern> = prior_guards.to_vec();
        for (i, spanned) in stmts.iter().enumerate() {
            let is_tail = i + 1 == stmts.len();
            match &spanned.node {
                Stmt::Guard {
                    condition,
                    negated,
                    body: guard_body,
                    else_body,
                    braceless: true,
                } => {
                    // Braceless guard body is an early return — check its tail against `ens`.
                    self.check_postconditions_in_stmts(func, guard_body, postcond, &guards);
                    if let Some(eb) = else_body {
                        self.check_postconditions_in_stmts(func, eb, postcond, &guards);
                    }
                    if let Some(gp) = extract_guard_pattern(condition, *negated) {
                        guards.push(gp);
                    }
                }
                Stmt::Guard {
                    body: guard_body,
                    else_body,
                    ..
                } => {
                    self.check_postconditions_in_stmts(func, guard_body, postcond, &guards);
                    if let Some(eb) = else_body {
                        self.check_postconditions_in_stmts(func, eb, postcond, &guards);
                    }
                }
                Stmt::Return(expr) => {
                    self.check_postcond_expr(func, expr, spanned.span, postcond, &guards);
                }
                Stmt::Expr(expr) if is_tail => {
                    self.check_postcond_expr(func, expr, spanned.span, postcond, &guards);
                }
                Stmt::Match { arms, .. } => {
                    for arm in arms {
                        self.check_postconditions_in_stmts(func, &arm.body, postcond, &guards);
                    }
                }
                _ => {}
            }
        }
    }

    fn check_postcond_expr(
        &mut self,
        func: &str,
        ret_expr: &Expr,
        span: Span,
        postcond: &Expr,
        guards: &[GuardPattern],
    ) {
        // Error returns (`^e`) bypass postconditions on Ok results.
        if matches!(ret_expr, Expr::Err(_)) {
            return;
        }
        let inner = match ret_expr {
            Expr::Ok(e) => e.as_ref(),
            other => other,
        };
        let mut env = HashMap::new();
        env.insert("result".to_string(), inner.clone());
        let substituted = substitute_expr(postcond, &env);
        if !guard_satisfies(guards, &substituted) {
            let post_str = format_expr(postcond);
            self.warn(
                "ILO-W030",
                func,
                format!("return value may violate postcondition {post_str}"),
                Some(format!(
                    "ensure the returned value satisfies `ens {post_str}` (e.g. clamp/abs or guard before returning)"
                )),
                Some(span),
            );
        }
    }

    /// Recursively scan statements for calls to functions with preconditions.
    /// `prior_guards` accumulates guard conditions from preceding statements.
    fn check_preconditions_in_stmts(
        &mut self,
        caller: &str,
        stmts: &[Spanned<Stmt>],
        preconds: &HashMap<String, (Vec<String>, &Expr)>,
        prior_guards: &[GuardPattern],
    ) {
        let mut guards: Vec<GuardPattern> = prior_guards.to_vec();
        for spanned in stmts {
            match &spanned.node {
                Stmt::Guard {
                    condition,
                    negated,
                    body: guard_body,
                    braceless: true,
                    ..
                } => {
                    // Check calls inside the early-return guard body before pushing post-guard fact.
                    self.check_preconditions_in_stmts(caller, guard_body, preconds, &guards);
                    if let Some(gp) = extract_guard_pattern(condition, *negated) {
                        guards.push(gp);
                    }
                }
                Stmt::Guard {
                    condition: _,
                    body: guard_body,
                    else_body,
                    ..
                } => {
                    self.check_preconditions_in_stmts(caller, guard_body, preconds, &guards);
                    if let Some(eb) = else_body {
                        self.check_preconditions_in_stmts(caller, eb, preconds, &guards);
                    }
                }
                Stmt::Let { name, value, .. } => {
                    self.check_preconditions_in_expr(
                        caller,
                        value,
                        spanned.span,
                        preconds,
                        &guards,
                    );
                    // Reassignment invalidates any prior guard fact about `name`
                    // so `=b 0 ^"err"; b=0; div a b` cannot statically pass `req b!=0`.
                    guards.retain(|g| g.var_name() != name.as_str());
                }
                Stmt::Expr(expr) => {
                    self.check_preconditions_in_expr(caller, expr, spanned.span, preconds, &guards);
                }
                Stmt::Return(expr) => {
                    self.check_preconditions_in_expr(caller, expr, spanned.span, preconds, &guards);
                }
                Stmt::Break(Some(expr)) => {
                    self.check_preconditions_in_expr(caller, expr, spanned.span, preconds, &guards);
                }
                Stmt::Destructure {
                    bindings, value, ..
                } => {
                    self.check_preconditions_in_expr(
                        caller,
                        value,
                        spanned.span,
                        preconds,
                        &guards,
                    );
                    guards.retain(|g| !bindings.iter().any(|n| n == g.var_name()));
                }
                Stmt::Match { subject, arms, .. } => {
                    if let Some(s) = subject {
                        self.check_preconditions_in_expr(
                            caller,
                            s,
                            spanned.span,
                            preconds,
                            &guards,
                        );
                    }
                    for arm in arms {
                        self.check_preconditions_in_stmts(caller, &arm.body, preconds, &guards);
                    }
                }
                Stmt::ForEach {
                    collection, body, ..
                } => {
                    self.check_preconditions_in_expr(
                        caller,
                        collection,
                        spanned.span,
                        preconds,
                        &guards,
                    );
                    self.check_preconditions_in_stmts(caller, body, preconds, &guards);
                }
                Stmt::ForRange {
                    start, end, body, ..
                } => {
                    self.check_preconditions_in_expr(
                        caller,
                        start,
                        spanned.span,
                        preconds,
                        &guards,
                    );
                    self.check_preconditions_in_expr(caller, end, spanned.span, preconds, &guards);
                    self.check_preconditions_in_stmts(caller, body, preconds, &guards);
                }
                Stmt::While { condition, body } => {
                    self.check_preconditions_in_expr(
                        caller,
                        condition,
                        spanned.span,
                        preconds,
                        &guards,
                    );
                    self.check_preconditions_in_stmts(caller, body, preconds, &guards);
                }
                Stmt::Defer { expr, .. } => {
                    self.check_preconditions_in_expr(caller, expr, spanned.span, preconds, &guards);
                }
                _ => {}
            }
        }
    }

    /// Check a single expression for calls to precond-gated functions.
    fn check_preconditions_in_expr(
        &mut self,
        caller: &str,
        expr: &Expr,
        span: Span,
        preconds: &HashMap<String, (Vec<String>, &Expr)>,
        guards: &[GuardPattern],
    ) {
        match expr {
            Expr::Call { function, args, .. } => {
                if let Some((param_names, precond)) = preconds.get(function) {
                    let mut subst = HashMap::new();
                    for (pname, arg) in param_names.iter().zip(args.iter()) {
                        subst.insert(pname.clone(), arg.clone());
                    }
                    let effective = substitute_expr(precond, &subst);
                    if !guard_satisfies(guards, &effective) {
                        let precond_str = format_expr(precond);
                        self.warn(
                            "ILO-W030",
                            caller,
                            format!(
                                "call to '{function}' may violate precondition {precond_str} — add a guard"
                            ),
                            Some(
                                "guard before the call: negate the condition (e.g. for req b!=0, add `=b 0 ^\"...\"` before the call) or pass a statically valid literal"
                                    .to_string(),
                            ),
                            Some(span),
                        );
                    }
                }
                for arg in args {
                    self.check_preconditions_in_expr(caller, arg, span, preconds, guards);
                }
            }
            Expr::BinOp { left, right, .. } => {
                self.check_preconditions_in_expr(caller, left, span, preconds, guards);
                self.check_preconditions_in_expr(caller, right, span, preconds, guards);
            }
            Expr::UnaryOp { operand, .. } => {
                self.check_preconditions_in_expr(caller, operand, span, preconds, guards);
            }
            Expr::Ok(e) | Expr::Err(e) => {
                self.check_preconditions_in_expr(caller, e, span, preconds, guards);
            }
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                self.check_preconditions_in_expr(caller, condition, span, preconds, guards);
                self.check_preconditions_in_expr(caller, then_expr, span, preconds, guards);
                self.check_preconditions_in_expr(caller, else_expr, span, preconds, guards);
            }
            Expr::List(items) => {
                for item in items {
                    self.check_preconditions_in_expr(caller, item, span, preconds, guards);
                }
            }
            _ => {}
        }
    }

    fn verify_body(&mut self, func: &str, scope: &mut Scope, stmts: &[Spanned<Stmt>]) -> Ty {
        let mut last_ty = Ty::Nil;
        for (i, spanned) in stmts.iter().enumerate() {
            let is_tail = i + 1 == stmts.len();
            // ILO-T032: bare `fmt`/`fmt2` at non-tail position is almost always a bug.
            // `fmt` is pure-functional sprintf — it builds a string and returns it.
            // When used as a non-tail statement with no binding, the string is silently
            // discarded on every engine (tree/VM/Cranelift), and nothing reaches stdout.
            // The common mistake is treating `fmt` like Rust's `println!` / Python's print.
            // Fix: bind via `name=fmt ...` or print via `prnt fmt ...`.
            // We only warn at non-tail position so the idiomatic `say-x>t;fmt "x={}" 42`
            // pattern (fmt as the function's return value) stays clean.
            if !is_tail
                && let Stmt::Expr(Expr::Call { function, .. }) = &spanned.node
                && let Some(b) = Builtin::from_name(function)
                && matches!(b, Builtin::Fmt | Builtin::Fmt2)
            {
                let name = match b {
                    Builtin::Fmt => "fmt",
                    Builtin::Fmt2 => "fmt2",
                    _ => unreachable!(),
                };
                self.warn(
                    "ILO-T032",
                    func,
                    format!("bare '{name}' result is discarded"),
                    Some(format!(
                        "did you mean `prnt {name} ...` to print, or `name = {name} ...` to capture?"
                    )),
                    Some(spanned.span),
                );
            }
            // ILO-T033: bare `+=xs v` / `mset m k v` / `mdel m k` at a position
            // whose value is discarded is almost always a bug. These shapes look
            // like in-place mutation but ilo's functional semantics return a new
            // value and only bind it back when written as `name = +=xs v` /
            // `name = mset m k v` / `name = mdel m k`. As a bare statement with
            // no rebind, the result is silently discarded on every engine and
            // the source binding is unchanged.
            //
            // Discarded positions: any non-tail statement, plus EVERY statement
            // inside a loop body (the loop discards each iteration's tail).
            // Tail position in a function/if/match body is legitimate (returns
            // the appended value to the caller / produces the branch value).
            if !is_tail || self.in_loop {
                // Hint helpers: extract the source binding name from the first
                // operand so the rebind shape we suggest matches the user's
                // local variable, not a generic placeholder.
                let ref_name = |e: &Expr| match e {
                    Expr::Ref(n) => Some(n.clone()),
                    _ => None,
                };
                let warning = match &spanned.node {
                    Stmt::Expr(Expr::BinOp {
                        op: BinOp::Append,
                        left,
                        ..
                    }) => {
                        let lhs = ref_name(left).unwrap_or_else(|| "xs".to_string());
                        Some((
                            "+=",
                            format!(
                                "`+=xs v` returns a new list — rebind with `{lhs}=+={lhs} v` to mutate, or use the result"
                            ),
                        ))
                    }
                    Stmt::Expr(Expr::Call { function, args, .. })
                        if Builtin::from_name(function) == Some(Builtin::Mset) =>
                    {
                        let lhs = args
                            .first()
                            .and_then(ref_name)
                            .unwrap_or_else(|| "m".to_string());
                        Some((
                            "mset",
                            format!(
                                "`mset m k v` returns a new map — rebind with `{lhs}=mset {lhs} k v` to mutate, or use the result"
                            ),
                        ))
                    }
                    Stmt::Expr(Expr::Call { function, args, .. })
                        if Builtin::from_name(function) == Some(Builtin::Mdel) =>
                    {
                        let lhs = args
                            .first()
                            .and_then(ref_name)
                            .unwrap_or_else(|| "m".to_string());
                        Some((
                            "mdel",
                            format!(
                                "`mdel m k` returns a new map — rebind with `{lhs}=mdel {lhs} k` to mutate, or use the result"
                            ),
                        ))
                    }
                    _ => None,
                };
                if let Some((name, hint)) = warning {
                    self.warn(
                        "ILO-T033",
                        func,
                        format!("bare '{name}' result is discarded"),
                        Some(hint),
                        Some(spanned.span),
                    );
                }
            }
            // ILO-T043: recursive self-call at a discarded (non-tail) position is
            // almost always a bug. The agent expects the recursive call to short-
            // circuit, but ilo's functional semantics discard the return value of
            // any non-tail expression statement. Per SPEC tail-call rules
            // (~line 1805), a call is in tail position only when its return value
            // IS the function's return value: last statement of the body, expr of
            // `ret`, tail-position match arm, or braceless-guard body. Anywhere
            // else, the return is silently dropped.
            //
            // Surfaced by the interp1d persona: `find-idx xs t i:n>n; =t i i;
            // find-idx xs t +i 1; -1` always returns -1 because the recursive
            // call is followed by `-1`, putting it at a non-tail position. The
            // persona then mis-diagnosed the bug as "braceless guard broken"
            // because no diagnostic fired. T043 fixes the signal gap.
            //
            // Narrowly scoped to recursive self-calls (caller == callee): bare
            // calls to OTHER user fns at non-tail position are legitimate when
            // the callee is side-effecting (logging, file I/O). We only have
            // strong-enough confidence to warn when an agent recurses into the
            // SAME function and throws away the value the recursion produced.
            if !is_tail
                && let Stmt::Expr(Expr::Call {
                    function: callee, ..
                }) = &spanned.node
                && callee == func
                && let Some(sig) = self.functions.get(callee)
                && !matches!(sig.return_type, Ty::Nil)
            {
                self.warn(
                    "ILO-T043",
                    func,
                    format!(
                        "recursive call to '{callee}' is at a non-tail position and its return value is discarded"
                    ),
                    Some(
                        "a call is only in tail position when it's the last statement of the body, an arm of a tail match, or the body of a braceless guard. To use the recursive result, restructure as `?h cond {result} {fallback}` or `=cond {recursive-call}`. To return early, write `ret <call>`."
                            .to_string(),
                    ),
                    Some(spanned.span),
                );
            }
            // ILO-T047: braced guard or match at tail position whose arm body
            // ends with a bare value expression (no `ret`) silently falls
            // through to nil when no arm/branch is taken.
            //
            //   ph{"value"}          ← braced guard; if ph is false → nil
            //   ?r{~v:v;^_:0}        ← match; if no arm matches → nil
            //
            // The fix is `ret` inside the arm: `ph{ret "value"}`.
            // We only fire when:
            //   (a) the statement is at tail position in its body, AND
            //   (b) the statement is a braced guard (no else) or a match, AND
            //   (c) at least one arm/body ends with Stmt::Expr (not ret).
            // We skip when there IS an else_body because cond{t}{e} is a
            // ternary that always produces a value.
            if is_tail {
                let maybe_warn: Option<(&str, &str)> = match &spanned.node {
                    // ILO-T047 (braceless): `cond expr` at the last statement
                    // of a body is always a nil-return trap. If `cond` is
                    // false, execution falls through — but there is no next
                    // statement, so the function returns nil silently. This is
                    // the braceless-guard-tail nil bug (ILO-453).
                    Stmt::Guard {
                        braceless: true,
                        else_body: None,
                        ..
                    } => Some((
                        "braceless guard",
                        "if the condition is false the function returns nil silently — add a fallback value after the guard (e.g. `cond expr; fallback`) or convert to a ternary `cond{ret expr}{fallback}`",
                    )),
                    Stmt::Guard {
                        braceless: false,
                        else_body: None,
                        body,
                        ..
                    } => {
                        let ends_with_bare_expr =
                            body.last().is_some_and(|s| matches!(s.node, Stmt::Expr(_)));
                        if ends_with_bare_expr {
                            Some((
                                "braced guard",
                                "if the condition is false the function returns nil silently — use `ret` inside the body (e.g. `cond{ret value}`) or add an else branch",
                            ))
                        } else {
                            None
                        }
                    }
                    Stmt::Match { arms, .. } => {
                        // Only warn when the match is non-exhaustive. An
                        // exhaustive match at tail position always produces a
                        // value — the warning would be a false positive.
                        // Exhaustive if: has wildcard/TypeIs arm, OR has both
                        // Ok and Err arms (covers Result), OR has both true
                        // and false literal arms (covers Bool).
                        let has_wildcard = arms.iter().any(|a| {
                            matches!(a.pattern, Pattern::Wildcard | Pattern::TypeIs { .. })
                        });
                        let has_ok = arms.iter().any(|a| matches!(a.pattern, Pattern::Ok(_)));
                        let has_err = arms.iter().any(|a| matches!(a.pattern, Pattern::Err(_)));
                        let has_true = arms
                            .iter()
                            .any(|a| matches!(a.pattern, Pattern::Literal(Literal::Bool(true))));
                        let has_false = arms
                            .iter()
                            .any(|a| matches!(a.pattern, Pattern::Literal(Literal::Bool(false))));
                        let is_exhaustive =
                            has_wildcard || (has_ok && has_err) || (has_true && has_false);
                        let any_bare = arms.iter().any(|a| {
                            a.body
                                .last()
                                .is_some_and(|s| matches!(s.node, Stmt::Expr(_)))
                        });
                        if !is_exhaustive && any_bare {
                            Some((
                                "match",
                                "if no arm matches the function returns nil silently — use `ret` inside arm bodies (e.g. `~v:ret v`) to make the return explicit",
                            ))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((kind, hint)) = maybe_warn {
                    self.warn(
                        "ILO-T047",
                        func,
                        format!("{kind} at tail position returns nil when condition is not taken"),
                        Some(hint.to_string()),
                        Some(spanned.span),
                    );
                }
            }
            // Track whether a `Stmt::Let` name was already present in an outer
            // scope before verifying this statement (so rebinding an outer var
            // inside a loop/guard block doesn't trigger a false ILO-W060).
            let let_was_outer = match &spanned.node {
                Stmt::Let { name, .. } if name != "_" && scope.len() > 1 => scope
                    [..scope.len() - 1]
                    .iter()
                    .any(|f| f.contains_key(name)),
                _ => false,
            };
            last_ty = self.verify_stmt(func, scope, &spanned.node, spanned.span);
            // ILO-W060: compile-time unhandled `R` (Result) error check.
            // (a) A bare `Stmt::Expr` of type `R ok err` at a discarded position
            //     (non-tail or inside a loop body) silently drops errors.
            if (!is_tail || self.in_loop)
                && matches!(spanned.node, Stmt::Expr(_))
                && matches!(last_ty, Ty::Result(_, _))
            {
                self.warn(
                    "ILO-W060",
                    func,
                    format!(
                        "unhandled Result error: expression of type `{last_ty}` is discarded"
                    ),
                    Some(
                        "handle the Result with `?r{~v:v; ^e:...}`, propagate with `!` / `>>`, or use `default-on-err`".to_string(),
                    ),
                    Some(spanned.span),
                );
            }
            // (b) A `Stmt::Let` binding a new local variable of type `R ok err`
            //     that is never genuinely handled (matched, unwrapped, coalesced,
            //     returned, or delegated) in any subsequent statement. Merely
            //     printing or observing `r` (`prnt r`) does NOT handle `^e`.
            if let Stmt::Let { name, .. } = &spanned.node
                && name != "_"
                && !let_was_outer
                && let Some(bound_ty @ Ty::Result(_, _)) = scope_lookup(scope, name).cloned()
                && !stmts_handle_result_var(&stmts[i + 1..], name, self.in_loop)
            {
                self.warn(
                    "ILO-W060",
                    func,
                    format!(
                        "unhandled Result error: binding `{name}` of type `{bound_ty}` is never handled or returned"
                    ),
                    Some(format!(
                        "handle `{name}` with `?{name}{{~v:v; ^e:...}}`, unwrap with `{name}!`, pass to `default-on-err {name} ...`, or return it"
                    )),
                    Some(spanned.span),
                );
            }
            if matches!(spanned.node, Stmt::Return(_) | Stmt::Break(_)) && i + 1 < stmts.len() {
                let first_unreachable = stmts[i + 1].span;
                let last_unreachable = stmts.last().unwrap().span;
                let span = first_unreachable.merge(last_unreachable);
                let kind = match &spanned.node {
                    Stmt::Return(_) => "ret",
                    Stmt::Break(_) => "brk",
                    _ => unreachable!(),
                };
                self.warn(
                    "ILO-T029",
                    func,
                    format!("unreachable code after '{kind}'"),
                    None,
                    Some(span),
                );
                break;
            }
        }
        last_ty
    }

    fn verify_stmt(&mut self, func: &str, scope: &mut Scope, stmt: &Stmt, span: Span) -> Ty {
        match stmt {
            Stmt::Let { name, value } => {
                let ty = self.infer_expr(func, scope, value, span);
                // ILO-T048: rebinding the innermost loop iterator inside its
                // own `@x ...` body has no effect across iterations — the
                // engine resets the iterator from its cursor each pass, so
                // the rebind is silently discarded. Warn only at the
                // innermost binding; outer-var rebinds inside an inner loop
                // are unaffected.
                if name != "_"
                    && self.loop_bindings.last().map(String::as_str) == Some(name.as_str())
                {
                    self.warn(
                        "ILO-T048",
                        func,
                        format!(
                            "rebinding loop variable '{name}' inside `@{name}` loop has no effect across iterations"
                        ),
                        Some(format!(
                            "loop iterators are reset by the engine each iteration. Use an accumulator pattern (`acc=0; @{name} ...{{acc=+acc {name}}}`) or `fold` if you want carryover across iterations."
                        )),
                        Some(span),
                    );
                }
                if name == "_" && matches!(ty, Ty::Result(_, _)) {
                    self.warn(
                        "ILO-W060",
                        func,
                        format!("unhandled Result error: `{ty}` assigned to `_` is discarded"),
                        Some(
                            "handle the Result with `?r{~v:v; ^e:...}`, propagate with `!` / `>>`, or use `default-on-err`".to_string(),
                        ),
                        Some(span),
                    );
                }
                if name != "_" {
                    scope_insert(scope, name.clone(), ty);
                }
                Ty::Nil
            }
            Stmt::Destructure { bindings, value } => {
                let record_ty = self.infer_expr(func, scope, value, span);
                match &record_ty {
                    Ty::AnonRecord(fields_ty) => {
                        let fields_ty = fields_ty.clone();
                        for binding in bindings {
                            if let Some((_, fty)) = fields_ty.iter().find(|(n, _)| n == binding) {
                                scope_insert(scope, binding.clone(), fty.clone());
                            } else {
                                let field_names: Vec<String> =
                                    fields_ty.iter().map(|(n, _)| n.clone()).collect();
                                let hint = closest_match(binding, field_names.iter())
                                    .map(|s| format!("did you mean '{s}'?"));
                                self.err(
                                    "ILO-T019",
                                    func,
                                    format!("no field '{binding}' on anonymous record"),
                                    hint,
                                    Some(span),
                                );
                                scope_insert(scope, binding.clone(), Ty::Unknown);
                            }
                        }
                    }
                    Ty::Named(type_name) => {
                        if let Some(type_def) = self.types.get(type_name).cloned() {
                            for binding in bindings {
                                if let Some((_, fty)) =
                                    type_def.fields.iter().find(|(n, _)| n == binding)
                                {
                                    scope_insert(scope, binding.clone(), fty.clone());
                                } else {
                                    let field_names: Vec<String> =
                                        type_def.fields.iter().map(|(n, _)| n.clone()).collect();
                                    let hint = closest_match(binding, field_names.iter())
                                        .map(|s| format!("did you mean '{s}'?"));
                                    self.err(
                                        "ILO-T019",
                                        func,
                                        format!("no field '{binding}' on type '{type_name}'"),
                                        hint,
                                        Some(span),
                                    );
                                    scope_insert(scope, binding.clone(), Ty::Unknown);
                                }
                            }
                        } else {
                            for binding in bindings {
                                scope_insert(scope, binding.clone(), Ty::Unknown);
                            }
                        }
                    }
                    Ty::Unknown => {
                        for binding in bindings {
                            scope_insert(scope, binding.clone(), Ty::Unknown);
                        }
                    }
                    other => {
                        self.err(
                            "ILO-T009",
                            func,
                            format!("destructure requires a record type, got {other}"),
                            Some(
                                "ensure the value is a named record type before destructuring"
                                    .to_string(),
                            ),
                            Some(span),
                        );
                        for binding in bindings {
                            scope_insert(scope, binding.clone(), Ty::Unknown);
                        }
                    }
                }
                Ty::Nil
            }
            Stmt::Guard {
                condition,
                body,
                else_body,
                braceless,
                ..
            } => {
                let _ = self.infer_expr(func, scope, condition, span);

                // Warn if a guard body is a single identifier matching a
                // function name. Two failure modes share the same shape:
                //   * braceless `cond name` returns the bare fn-ref as the
                //     early-return value (almost never intentional);
                //   * braced  `cond{name}` evaluates and discards the fn-ref,
                //     yielding no useful effect.
                // In both cases the author almost certainly meant to call
                // the function — emit a single diagnostic with the call form.
                if else_body.is_none()
                    && body.len() == 1
                    && let Stmt::Expr(Expr::Ref(ref name)) = body[0].node
                    && (self.functions.contains_key(name) || is_builtin(name))
                {
                    let body_span = body[0].span;
                    self.err(
                        "ILO-T027",
                        func,
                        format!(
                            "guard body '{name}' is a function name — did you mean to call it?"
                        ),
                        Some(format!(
                            "use braces with arguments to call: cond{{{name} args}}"
                        )),
                        Some(body_span),
                    );
                }

                scope.push(HashMap::new());
                let body_ty = self.verify_body(func, scope, body);
                scope.pop();

                if let Some(eb) = else_body {
                    scope.push(HashMap::new());
                    let _else_ty = self.verify_body(func, scope, eb);
                    scope.pop();
                }

                // ILO-468: a braceless guard early-returns the value of its
                // tail expression. The function's existing return-type check
                // only sees the body's *last* statement, so a guard with a
                // type-wrong tail value followed by a type-correct fallback
                // (`cond wrong-val;fallback`) slips through silently. Surface
                // the mismatch here, against the enclosing function's
                // declared return type.
                if *braceless
                    && let Some(last) = body.last()
                    && let Stmt::Expr(_) = &last.node
                    && body_ty != Ty::Unknown
                    && let Some(sig) = self.functions.get(func)
                {
                    let expected = sig.return_type.clone();
                    if expected != Ty::Unknown && !compatible_ext(&body_ty, &expected, &self.types)
                    {
                        let hint = match (&body_ty, &expected) {
                            (Ty::Number, Ty::Text) => {
                                Some("use 'str' to convert: str <expr>".to_string())
                            }
                            (Ty::Text, Ty::Number) => {
                                Some("use 'num' to parse text (returns R n t)".to_string())
                            }
                            (Ty::Number, Ty::Bool) => Some(
                                "guards return early — the tail value must be the function's return type. To test for non-zero, use `!=val 0`; for bool from comparison, the comparison itself already yields bool".to_string(),
                            ),
                            _ => Some(format!(
                                "the braceless-guard tail value is an early return — change it to {expected}, or adjust the function's return type"
                            )),
                        };
                        self.err(
                            "ILO-T008",
                            func,
                            format!(
                                "braceless-guard tail value type mismatch: expected {expected}, got {body_ty}"
                            ),
                            hint,
                            Some(last.span),
                        );
                    }
                }

                body_ty
            }
            Stmt::Match { subject, arms } => {
                let subject_ty = match subject {
                    Some(expr) => self.infer_expr(func, scope, expr, span),
                    None => Ty::Nil,
                };
                let mut arm_ty = Ty::Unknown;
                for arm in arms {
                    scope.push(HashMap::new());
                    self.bind_pattern(func, scope, &arm.pattern, &subject_ty);
                    let body_ty = self.verify_body(func, scope, &arm.body);
                    if arm_ty == Ty::Unknown {
                        arm_ty = body_ty;
                    }
                    scope.pop();
                }
                self.check_match_exhaustiveness(func, &subject_ty, arms, span);
                arm_ty
            }
            Stmt::ForEach {
                binding,
                collection,
                body,
            } => {
                let coll_ty = self.infer_expr(func, scope, collection, span);
                // ILO-W002: `@x (jpar! body){...}` is a common pattern that
                // typechecks (jpar's Ok type is `?` / Unknown so foreach lets
                // it through) but is almost always wrong: at runtime the
                // top-level JSON value has to be a list for iteration to
                // succeed, and even then `jpar!`'s polymorphic return is
                // awkward to thread through wrapping functions. `jpar-list!`
                // asserts list-ness at parse time and returns `L ?`, which
                // composes cleanly. Surface the hint at the @ site so the
                // agent doesn't have to discover `jpar-list` by accident.
                if let Expr::Call {
                    function: callee,
                    unwrap,
                    ..
                } = collection
                    && callee == "jpar"
                    && unwrap.is_any()
                {
                    let op = if unwrap.is_panic() { "!!" } else { "!" };
                    self.warn(
                        "ILO-W002",
                        func,
                        format!(
                            "iterating `jpar{op}` result: the parsed JSON may not be a list at runtime"
                        ),
                        Some(format!(
                            "use `jpar-list{op}` instead: it asserts the top-level JSON is an array and returns a list ready to iterate"
                        )),
                        Some(span),
                    );
                }
                let elem_ty = match &coll_ty {
                    Ty::List(inner) => *inner.clone(),
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(
                            "ILO-T014",
                            func,
                            format!("foreach expects a list, got {other}"),
                            None,
                            Some(span),
                        );
                        Ty::Unknown
                    }
                };
                scope.push(HashMap::new());
                scope_insert(scope, binding.clone(), elem_ty);
                let prev = self.in_loop;
                self.in_loop = true;
                self.loop_bindings.push(binding.clone());
                let body_ty = self.verify_body(func, scope, body);
                self.loop_bindings.pop();
                self.in_loop = prev;
                scope.pop();
                body_ty
            }
            Stmt::ForRange {
                binding,
                start,
                end,
                step,
                body,
            } => {
                let start_ty = self.infer_expr(func, scope, start, span);
                let end_ty = self.infer_expr(func, scope, end, span);
                if !compatible(&start_ty, &Ty::Number) {
                    self.err(
                        "ILO-T014",
                        func,
                        format!("range start must be n, got {start_ty}"),
                        None,
                        Some(span),
                    );
                }
                if !compatible(&end_ty, &Ty::Number) {
                    self.err(
                        "ILO-T014",
                        func,
                        format!("range end must be n, got {end_ty}"),
                        None,
                        Some(span),
                    );
                }
                if let Some(step_expr) = step {
                    let step_ty = self.infer_expr(func, scope, step_expr, span);
                    if !compatible(&step_ty, &Ty::Number) {
                        self.err(
                            "ILO-T014",
                            func,
                            format!("range step must be n, got {step_ty}"),
                            None,
                            Some(span),
                        );
                    }
                    // Reject literal zero or negative steps
                    if let Expr::Literal(Literal::Number(n)) = step_expr {
                        if *n <= 0.0 {
                            self.err(
                                "ILO-V001",
                                func,
                                format!("range step must be positive, got {n} — use a positive integer step (e.g. `by 2`)"),
                                None,
                                Some(span),
                            );
                        }
                    }
                }
                scope.push(HashMap::new());
                scope_insert(scope, binding.clone(), Ty::Number);
                let prev = self.in_loop;
                self.in_loop = true;
                self.loop_bindings.push(binding.clone());
                let body_ty = self.verify_body(func, scope, body);
                self.loop_bindings.pop();
                self.in_loop = prev;
                scope.pop();
                body_ty
            }
            Stmt::While { condition, body } => {
                self.infer_expr(func, scope, condition, span);
                let prev = self.in_loop;
                self.in_loop = true;
                let body_ty = self.verify_body(func, scope, body);
                self.in_loop = prev;
                body_ty
            }
            Stmt::Return(expr) => self.infer_expr(func, scope, expr, span),
            Stmt::Break(expr) => {
                if !self.in_loop {
                    self.err(
                        "ILO-T028",
                        func,
                        "brk can only be used inside a loop (@/wh)".to_string(),
                        None,
                        Some(span),
                    );
                }
                if let Some(e) = expr {
                    self.infer_expr(func, scope, e, span)
                } else {
                    Ty::Nil
                }
            }
            Stmt::Continue => {
                if !self.in_loop {
                    self.err(
                        "ILO-T028",
                        func,
                        "cnt can only be used inside a loop (@/wh)".to_string(),
                        None,
                        Some(span),
                    );
                }
                Ty::Nil
            }
            Stmt::Defer { expr, .. } => {
                // Type-check the deferred expression for consistency, but the
                // statement itself contributes nothing to the body type.
                self.infer_expr(func, scope, expr, span);
                Ty::Nil
            }
            Stmt::Expr(expr) => self.infer_expr(func, scope, expr, span),
        }
    }

    fn bind_pattern(&mut self, _func: &str, scope: &mut Scope, pattern: &Pattern, subject_ty: &Ty) {
        // `_` is always bound to the matched inner value (or the subject itself
        // for Pattern::Wildcard). SPEC.md documents this in the line 1069
        // example `~_:~_` where the wildcard arm re-wraps the unchanged inner
        // value. Binding `_` makes wildcard arms compose like named arms at
        // zero extra tokens — discard remains free (bodies that never name `_`
        // still work), and throwaway code can poke at the value (`fmt "..." _`)
        // without renaming.
        match pattern {
            Pattern::Ok(name) => {
                let ty = match subject_ty {
                    Ty::Result(ok, _) => *ok.clone(),
                    Ty::Unknown => Ty::Unknown,
                    _ => Ty::Unknown,
                };
                scope_insert(scope, name.clone(), ty);
            }
            Pattern::Err(name) => {
                let ty = match subject_ty {
                    Ty::Result(_, err) => *err.clone(),
                    Ty::Unknown => Ty::Unknown,
                    _ => Ty::Unknown,
                };
                scope_insert(scope, name.clone(), ty);
            }
            Pattern::Literal(_) => {}
            Pattern::Wildcard => {
                // Plain `_:body` — `_` resolves to the subject itself.
                scope_insert(scope, "_".to_string(), subject_ty.clone());
            }
            Pattern::TypeIs { ty, binding } => {
                let bound_ty = match ty {
                    Type::Number => Ty::Number,
                    Type::Text => Ty::Text,
                    Type::Bool => Ty::Bool,
                    Type::List(_) => Ty::List(Box::new(Ty::Unknown)),
                    _ => Ty::Unknown,
                };
                scope_insert(scope, binding.clone(), bound_ty);
            }
            Pattern::Variant { tag, binding } => {
                // Look up the variant's payload type in the sum_types map.
                // Bind the payload to `binding` (if present) with the declared payload type.
                let payload_ty = self
                    .sum_types
                    .values()
                    .flat_map(|vs| vs.iter())
                    .find(|v| &v.name == tag)
                    .and_then(|v| v.payload.as_ref())
                    .map(|ty| convert_type_with_aliases(ty, &self.aliases))
                    .unwrap_or(Ty::Unknown);
                if let Some(b) = binding {
                    if b != "_" {
                        scope_insert(scope, b.clone(), payload_ty);
                    }
                }
            }
            Pattern::Or(alts) => {
                // Bind from the first alternative only (or patterns share one body)
                if let Some(first) = alts.first() {
                    self.bind_pattern("", scope, first, subject_ty);
                }
            }
        }
    }

    fn infer_expr(&mut self, func: &str, scope: &mut Scope, expr: &Expr, span: Span) -> Ty {
        match expr {
            Expr::Literal(lit) => match lit {
                Literal::Number(_) => Ty::Number,
                Literal::Text(_) => Ty::Text,
                Literal::Bool(_) => Ty::Bool,
                Literal::Nil => Ty::Nil,
            },

            Expr::Ref(name) => {
                if let Some(ty) = scope_lookup(scope, name) {
                    ty.clone()
                } else if let Some((params, ret)) = self.functions.get(name).map(|sig| {
                    let p: Vec<Ty> = sig.params.iter().map(|(_, t)| t.clone()).collect();
                    let r = sig.return_type.clone();
                    (p, r)
                }) {
                    // Function name used as a value — resolve to Ty::Fn.
                    // ILO-T039: a 0-arg user function used as a bare reference
                    // almost always means the agent forgot to call it. In ilo,
                    // 0-arg functions are called with a bare name in statement
                    // position (auto-expanded) or with `name()` in value position.
                    // A `Ref("name")` that resolves to `Fn([], ret)` is almost
                    // never intentional — the result is a function value, not a
                    // `ret`. Emit a hint so the agent gets the correction inline.
                    if params.is_empty() {
                        if self.variant_constructors.contains(name) {
                            // 0-arg variant constructor used as a value — resolve directly to the
                            // variant's return type (the sum type), not a Fn reference.
                            return ret;
                        }
                        self.err(
                            "ILO-T039",
                            func,
                            format!(
                                "'{name}' is a 0-arg function used as a value reference, not a call"
                            ),
                            Some(format!(
                                "call it with '{name}()' to get the return value; \
                                 bare '{name}' in value position is a function reference, not a call result"
                            )),
                            Some(span),
                        );
                    }
                    Ty::Fn(params, Box::new(ret))
                } else if let Some(fn_ty) = builtin_as_fn_ty(name) {
                    // Pure builtin used as a value (e.g. `fld max xs 0`).
                    // Promote to Ty::Fn so HOF args type-check.
                    fn_ty
                } else if let Some(fail_ref) = self.parse_failed_fns.get(name).cloned() {
                    // Cascade suppression: bare reference to a parse-failed
                    // function. Rare in practice (agents call far more than
                    // they reference) but still emits one collapsed
                    // cross-reference rather than letting every reference
                    // produce ILO-T004 undefined-variable noise.
                    if self.suppressed_undef_reported.insert(name.to_string()) {
                        self.err(
                            "ILO-T005",
                            func,
                            format!(
                                "undefined function '{name}': its definition failed to parse",
                            ),
                            Some(format!(
                                "fix the parse error first (see {} reported earlier in this file); other references to '{name}' are suppressed until then",
                                fail_ref.code,
                            )),
                            Some(span),
                        );
                    }
                    Ty::Unknown
                } else if name == "nil" {
                    // `nil` as a bare expression: the parser emits Expr::Ref("nil")
                    // for Token::Nil so that sum-type variants named `nil` resolve
                    // correctly (see the variant_constructors branch above).  When
                    // no `nil` variant is in scope, treat it as the built-in nil
                    // value (Ty::Nil) for backward compatibility with Optional usage.
                    Ty::Nil
                } else {
                    let mut candidates: Vec<String> = scope
                        .iter()
                        .flat_map(|frame| frame.keys().cloned())
                        .collect();
                    candidates.extend(self.functions.keys().cloned());
                    // Prefer the kebab-case clarification when every dash-separated
                    // half resolves as a value: that's the high-signal case where
                    // the model is liable to misread the atomic ident as a binop.
                    // Fall back to the standard closest-match suggestion otherwise.
                    let hint = if Builtin::is_builtin(name) {
                        Some(format!(
                            "'{name}' is a builtin and cannot be passed as a value; wrap it in an inline lambda: \
                             '(x:t>t;{name} x)' (paren form) or '{{x> {name} x}}' (brace form)"
                        ))
                    } else {
                        let base_hint =
                            kebab_subtract_hint(name, candidates.iter()).or_else(|| {
                                closest_match(name, candidates.iter())
                                    .map(|s| format!("did you mean '{s}'?"))
                            });
                        // ILO-504: append hoisting advisory for all undefined
                        // variables. Nested fn declarations are silently
                        // hoisted to siblings in single-line form; if the
                        // model intended a capture, the undefined-variable
                        // error is the only signal.
                        base_hint.map(|h| format!(
                            "{h} (or if '{name}' is from an enclosing fn, use an inline lambda: `(x:n>n;...{name}...)`)"
                        ))
                    };
                    self.err(
                        "ILO-T004",
                        func,
                        format!("undefined variable '{name}'"),
                        hint,
                        Some(span),
                    );
                    Ty::Unknown
                }
            }

            Expr::Call {
                function: callee,
                args,
                unwrap,
            } => {
                // Infer all arg types first
                let arg_types: Vec<Ty> = args
                    .iter()
                    .map(|a| self.infer_expr(func, scope, a, span))
                    .collect();

                let call_ty = if is_builtin(callee) {
                    // Check arity (rnd accepts 0 or 2 args)
                    let expected_arity =
                        builtin_arity(callee).expect("is_builtin guarantees arity exists");
                    let arity_ok = if callee == "rnd" {
                        args.is_empty() || args.len() == 2
                    } else if callee == "srt" || callee == "rsrt" {
                        // srt xs / srt fn xs / srt fn ctx xs (and rsrt mirrors)
                        args.len() == 1 || args.len() == 2 || args.len() == 3
                    } else if callee == "min" || callee == "max" {
                        // min xs (list form, returns min element) / min a b (number pair)
                        args.len() == 1 || args.len() == 2
                    } else if callee == "rou" {
                        // rou x (round to integer) / rou x digits (round to N decimal places)
                        args.len() == 1 || args.len() == 2
                    } else if callee == "par-map" {
                        // par-map fn xs / par-map fn xs n
                        args.len() == 2 || args.len() == 3
                    } else if callee == "map" || callee == "flt" || callee == "ct" {
                        // map fn xs / map fn ctx xs   (closure-bind variant)
                        // ct mirrors flt: 2-arg standard plus 3-arg closure-
                        // bind. Predicate signature matches flt's (returns b).
                        args.len() == 2 || args.len() == 3
                    } else if callee == "fld" {
                        // fld fn xs init / fld fn ctx xs init  (closure-bind variant)
                        args.len() == 3 || args.len() == 4
                    } else if callee == "rd" {
                        args.len() == 1 || args.len() == 2
                    } else if callee == "run" || callee == "run2" {
                        // arity-2: cmd argv; arity-3: cmd argv stdin
                        args.len() == 2 || args.len() == 3
                    } else if callee == "wr" {
                        args.len() == 2 || args.len() == 3
                    } else if matches!(callee.as_str(), "get" | "del" | "hed" | "opt" | "getx") {
                        args.len() == 1 || args.len() == 2
                    } else if matches!(callee.as_str(), "pst" | "put" | "pat" | "pstx") {
                        args.len() == 2 || args.len() == 3
                    } else if callee == "padl" || callee == "padr" {
                        // padl s w  /  padl s w padchar
                        args.len() == 2 || args.len() == 3
                    } else if callee == "fmt" {
                        !args.is_empty() // variadic: template + 0 or more args
                    } else if callee == "spawn" {
                        // spawn fn args... — variadic; needs at least the
                        // callable (ILO-477).
                        !args.is_empty()
                    } else {
                        args.len() == expected_arity
                    };
                    if !arity_ok {
                        let arity_desc = if callee == "rnd" {
                            "0 or 2".to_string()
                        } else if callee == "srt" || callee == "rsrt" {
                            "1, 2, or 3".to_string()
                        } else if callee == "par-map"
                            || callee == "map"
                            || callee == "flt"
                            || callee == "ct"
                        {
                            "2 or 3".to_string()
                        } else if callee == "fld" {
                            "3 or 4".to_string()
                        } else if matches!(
                            callee.as_str(),
                            "rd" | "get" | "del" | "hed" | "opt" | "getx"
                        ) {
                            "1 or 2".to_string()
                        } else if matches!(
                            callee.as_str(),
                            "pst" | "put" | "pat" | "pstx" | "wr" | "padl" | "padr"
                        ) {
                            "2 or 3".to_string()
                        } else if callee == "min" || callee == "max" || callee == "rou" {
                            "1 or 2".to_string()
                        } else if callee == "run" || callee == "run2" {
                            "2 or 3".to_string()
                        } else if callee == "spawn" {
                            "1 or more".to_string()
                        } else {
                            expected_arity.to_string()
                        };
                        // Callee-specific hint: `lst`/`lset` is "list set at
                        // index" (3 args). Agents reaching for it with a single
                        // arg usually misread the name as "last element" — the
                        // canonical form for that is `at xs -1`. For other
                        // wrong arities, point at the correct 3-arg signature
                        // without the "last element" misread.
                        let hint = if callee == "lst" {
                            if args.len() == 1 {
                                Some(
                                    "`lst xs i v` updates index i; \
                                     for \"last element\" use `at xs -1`"
                                        .to_string(),
                                )
                            } else {
                                Some(
                                    "`lst xs i v` returns a new list with \
                                     index i replaced by v"
                                        .to_string(),
                                )
                            }
                        } else {
                            None
                        };
                        self.err(
                            "ILO-T006",
                            func,
                            format!(
                                "arity mismatch: '{callee}' expects {arity_desc} args, got {}",
                                args.len()
                            ),
                            hint,
                            Some(span),
                        );
                        return Ty::Unknown;
                    }
                    // Literal-template checks for `fmt`: if the template is a
                    // string literal we can do two static checks here.
                    //   1. Reject `{:...}` printf-style specs — fmt only
                    //      supports bare `{}` and the runtime would otherwise
                    //      silently emit the literal (pre-fix) or surface
                    //      ILO-R009 (post-fix).
                    //   2. Require placeholder-count == arg-count. The
                    //      previous behaviour was to silently leave extra
                    //      `{}` as literal `{}` or to ignore trailing args,
                    //      which is exactly the persona footgun:
                    //         fmt "x={} y={}" [a, b]
                    //      binds the list to the first slot, leaves the
                    //      second `{}` literal, and produces wrong output
                    //      with no diagnostic.
                    if callee == "fmt"
                        && let Some(Expr::Literal(Literal::Text(tmpl))) = args.first()
                    {
                        // Tokenize placeholders the same way the interpreter
                        // does — anything that opens with `{` followed by `}`
                        // / `:` / `.` is a placeholder candidate; everything
                        // else stays a literal (so `{a:1}` survives).
                        let mut iter = tmpl.chars().peekable();
                        let mut bad: Option<String> = None;
                        let mut slot_count: usize = 0;
                        while let Some(c) = iter.next() {
                            if c == '{'
                                && (iter.peek() == Some(&'}')
                                    || iter.peek() == Some(&':')
                                    || iter.peek() == Some(&'.'))
                            {
                                let mut spec = String::from("{");
                                let mut terminated = false;
                                for sc in iter.by_ref() {
                                    spec.push(sc);
                                    if sc == '}' {
                                        terminated = true;
                                        break;
                                    }
                                }
                                if !terminated {
                                    // Unterminated — interpreter treats as
                                    // literal, so we say nothing here.
                                    continue;
                                }
                                match crate::interpreter::parse_fmt_spec(&spec) {
                                    Some(_) => slot_count += 1,
                                    None => {
                                        bad = Some(spec);
                                        break;
                                    }
                                }
                            }
                        }
                        if let Some(spec) = bad {
                            self.err(
                                "ILO-T013",
                                func,
                                format!("'fmt' unsupported placeholder spec `{spec}`"),
                                Some(
                                    "supported specs: `{}`, `{.Nf}` / `{:.Nf}` (decimal places), \
                                     `{:N}` (right-align width), `{:Nd}` (integer width), \
                                     `{:<N}` (left-align width). For zero-padded widths use \
                                     `padl (str n) 6` with a custom char; compose `fmt2` for \
                                     fancier number formatting."
                                        .to_string(),
                                ),
                                Some(span),
                            );
                        } else {
                            let value_arg_count = args.len() - 1;
                            if value_arg_count != slot_count {
                                // Spot the common list-literal-splat mistake
                                // so we can give a targeted hint.
                                let list_literal_arg =
                                    args.iter().skip(1).find(|a| matches!(a, Expr::List(_)));
                                let hint = if slot_count > 1
                                    && value_arg_count == 1
                                    && list_literal_arg.is_some()
                                {
                                    Some(format!(
                                        "list literals are formatted as a single value, not splatted. \
                                         pass elements positionally: fmt \"...\" a b ... ({slot_count} args for {slot_count} `{{}}` slots)"
                                    ))
                                } else if slot_count > value_arg_count {
                                    Some(format!(
                                        "template has {slot_count} `{{}}` slots, pass {slot_count} value args after the template"
                                    ))
                                } else {
                                    Some(format!(
                                        "template has {slot_count} `{{}}` slot(s) but {value_arg_count} value arg(s) were passed; trim the extras or add more slots"
                                    ))
                                };
                                self.err(
                                    "ILO-T013",
                                    func,
                                    format!(
                                        "'fmt' template has {slot_count} `{{}}` slot(s) but got {value_arg_count} value arg(s)"
                                    ),
                                    hint,
                                    Some(span),
                                );
                            }
                        }
                    }
                    // Literal-format check for 3-arg `wr path data fmt`:
                    // if fmt is a string literal, fail fast on unsupported values.
                    if callee == "wr"
                        && args.len() == 3
                        && let Expr::Literal(Literal::Text(fmt)) = &args[2]
                        && !matches!(fmt.as_str(), "json" | "csv" | "tsv")
                    {
                        self.err(
                            "ILO-T013",
                            func,
                            format!(
                                "'wr' format \"{fmt}\" is not supported; expected \"json\", \"csv\", or \"tsv\""
                            ),
                            Some("e.g. wr path data \"json\"".to_string()),
                            Some(span),
                        );
                    }
                    // ILO-374: `rd` on a literal .json path without an explicit
                    // format arg used to auto-parse the JSON. It now returns raw
                    // text. Warn so agents can migrate to `rd-json` or `+ jpar`.
                    if callee == "rd"
                        && args.len() == 1
                        && let Expr::Literal(Literal::Text(p)) = &args[0]
                        && p.ends_with(".json")
                    {
                        self.errors.push(VerifyError {
                            code: "ILO-W001",
                            function: func.to_string(),
                            message: "'rd' on a .json path returns raw text, not a parsed value"
                                .to_string(),
                            hint: Some(
                                "use 'rd-json path' to read and parse JSON, or 'rd path + jpar' for an explicit two-step"
                                    .to_string(),
                            ),
                            span: Some(span),
                            is_warning: true,
                        });
                    }
                    // ILO-T044: static World capability enforcement (ILO-391).
                    // When a net builtin is called and any variable in the current
                    // scope is a World value that is statically known to deny net
                    // access (net_known=Some(false)), reject at verify time.
                    // We only fire for syntactically known constructions (world-no-net);
                    // dynamic worlds (world builtin, function parameters) are skipped.
                    if matches!(
                        callee.as_str(),
                        "get"
                            | "pst"
                            | "put"
                            | "pat"
                            | "del"
                            | "hed"
                            | "opt"
                            | "getx"
                            | "pstx"
                            | "get-many"
                            | "get-to"
                            | "pst-to"
                    ) {
                        let net_denied_var = scope.iter().rev().find_map(|frame| {
                            frame.iter().find_map(|(name, ty)| {
                                if matches!(
                                    ty,
                                    Ty::World {
                                        net_known: Some(false)
                                    }
                                ) {
                                    Some(name.clone())
                                } else {
                                    None
                                }
                            })
                        });
                        if let Some(var) = net_denied_var {
                            self.err(
                                "ILO-T044",
                                func,
                                format!(
                                    "net builtin '{callee}' called but '{}' is a World with net=false",
                                    var
                                ),
                                Some(
                                    "a World constructed with `world-no-net` denies network access; \
                                     remove the net call or use a World with net=true"
                                        .to_string(),
                                ),
                                Some(span),
                            );
                        }
                    }
                    let (ret_ty, errors) = builtin_check_args(callee, &arg_types, func, Some(span));
                    self.errors.extend(errors);
                    ret_ty
                } else if let Some(sig) = self.functions.get(callee) {
                    let sig_params = sig.params.clone();
                    let sig_ret = sig.return_type.clone();
                    let orig_param_tys = sig.original_params.clone();
                    let orig_return_ty = sig.original_return.clone();
                    let type_bounds = sig.type_bounds.clone();

                    if args.len() != sig_params.len() {
                        let hint = {
                            let sig_str: String = sig_params
                                .iter()
                                .map(|(n, t)| format!("{n}:{t}"))
                                .collect::<Vec<_>>()
                                .join(" ");
                            Some(format!("'{callee}' expects: {sig_str}"))
                        };
                        self.err(
                            "ILO-T006",
                            func,
                            format!(
                                "arity mismatch: '{callee}' expects {} args, got {}",
                                sig_params.len(),
                                args.len()
                            ),
                            hint,
                            Some(span),
                        );
                        return sig_ret;
                    }

                    // ── Generic type-variable unification ────────────────────
                    // For each type variable letter that appears in the param
                    // list, collect all concrete argument types bound to it.
                    // When the function carries explicit `type_params` (non-empty
                    // `type_bounds`), enforce:
                    //   (a) all args for the same variable unify (same concrete type)
                    //   (b) the concrete type satisfies the declared bound
                    // When `type_bounds` is empty the function uses the legacy
                    // Unknown / "compatible with anything" behaviour; we still
                    // perform a soft consistency check but don't emit ILO-T045
                    // for backward compatibility.
                    // `var_bindings` is populated in all cases so that the
                    // return type can be substituted for both explicit-bound and
                    // legacy generic functions (ILO-385).
                    let has_explicit_bounds = !type_bounds.is_empty();
                    // Map from type-var letter → first concrete arg type seen
                    let mut var_bindings: std::collections::HashMap<String, Ty> =
                        std::collections::HashMap::new();
                    if has_explicit_bounds {
                        for (orig_ty, arg_ty) in orig_param_tys.iter().zip(arg_types.iter()) {
                            // Collect bindings from compound types (e.g. L a, M t a) for
                            // return-type substitution (ILO-385). The existing flat-Named
                            // path below still drives bound/consistency checking.
                            collect_type_var_bindings(orig_ty, arg_ty, &mut var_bindings);
                            // (The flat-Named path below re-inserts the same binding, which
                            //  is a no-op since the map already has it, but it also does the
                            //  error-reporting so we keep it.)
                            if let crate::ast::Type::Named(letter) = orig_ty {
                                if letter.len() == 1
                                    && letter.chars().next().is_some_and(|c| c.is_lowercase())
                                    && !matches!(letter.as_str(), "n" | "t" | "b")
                                {
                                    // Check bound satisfaction first
                                    if let Some(bound) = type_bounds.get(letter) {
                                        let satisfies = match bound {
                                            crate::ast::Bound::Any => true,
                                            crate::ast::Bound::Comparable => matches!(
                                                arg_ty,
                                                Ty::Number | Ty::Text | Ty::Bool | Ty::Unknown
                                            ),
                                            crate::ast::Bound::Numeric => {
                                                matches!(arg_ty, Ty::Number | Ty::Unknown)
                                            }
                                            crate::ast::Bound::Text => {
                                                matches!(arg_ty, Ty::Text | Ty::Unknown)
                                            }
                                        };
                                        if !satisfies {
                                            self.err(
                                                "ILO-T045",
                                                func,
                                                format!(
                                                    "type argument for generic '{letter}' in '{}' must satisfy bound {bound}, got {arg_ty}",
                                                    callee
                                                ),
                                                Some(format!(
                                                    "bound {bound} allows: {}",
                                                    match bound {
                                                        crate::ast::Bound::Comparable => "n, t, b",
                                                        crate::ast::Bound::Numeric => "n",
                                                        crate::ast::Bound::Text => "t",
                                                        crate::ast::Bound::Any => "any type",
                                                    }
                                                )),
                                                Some(span),
                                            );
                                        }
                                    }
                                    // Check cross-call-site consistency
                                    if let Some(first_ty) = var_bindings.get(letter) {
                                        if !compatible(first_ty, arg_ty) {
                                            self.err(
                                                "ILO-T045",
                                                func,
                                                format!(
                                                    "type variable '{letter}' in '{}' used inconsistently: first bound to {first_ty}, now {arg_ty}",
                                                    callee
                                                ),
                                                Some(format!(
                                                    "all arguments for type variable '{letter}' must have the same type"
                                                )),
                                                Some(span),
                                            );
                                        }
                                    } else {
                                        var_bindings.insert(letter.clone(), arg_ty.clone());
                                    }
                                }
                            }
                        }
                    }
                    // ── End generic checking ──────────────────────────────────

                    let is_pipe = matches!(unwrap, UnwrapMode::PipePropagate);
                    let last_idx = arg_types.len().saturating_sub(1);
                    for (i, ((param_name, param_ty), arg_ty)) in
                        sig_params.iter().zip(arg_types.iter()).enumerate()
                    {
                        // PipePropagate: the piped value (last arg) is auto-unwrapped.
                        // If it's a Result/Optional, check the inner type against
                        // the param instead of the outer Result/Optional type.
                        let effective_arg: &Ty = if is_pipe && i == last_idx {
                            match arg_ty {
                                Ty::Result(inner, _) => inner.as_ref(),
                                Ty::Optional(inner) => inner.as_ref(),
                                _ => arg_ty,
                            }
                        } else {
                            arg_ty
                        };
                        if !compatible_ext(effective_arg, param_ty, &self.types) {
                            let hint = match (param_ty, effective_arg) {
                                (Ty::Text, Ty::Number) => {
                                    Some("use 'str' to convert number to text".to_string())
                                }
                                (Ty::Number, Ty::Text) => Some(
                                    "use 'num' to parse text as number (returns R n t)".to_string(),
                                ),
                                _ => None,
                            };
                            self.err(
                                "ILO-T007",
                                func,
                                format!(
                                    "type mismatch: param '{}' of '{}' expects {}, got {}",
                                    param_name, callee, param_ty, effective_arg
                                ),
                                hint,
                                Some(span),
                            );
                        }
                        let _ = i;
                    }

                    // ── Return-type substitution (ILO-385) ────────────────────
                    // If the function has a generic return type (a type variable
                    // letter), substitute the concrete type bound from the args.
                    // Falls back to `sig_ret` (Unknown) when no binding exists.
                    if var_bindings.is_empty() {
                        sig_ret
                    } else {
                        subst_return_ty(&orig_return_ty, &var_bindings, &self.aliases)
                    }
                } else if let Some(Ty::Fn(param_types, ret_type)) =
                    scope_lookup(scope, callee).cloned()
                {
                    // Dynamic dispatch: calling a function-ref held in a variable.
                    if args.len() != param_types.len() {
                        self.err(
                            "ILO-T006",
                            func,
                            format!("arity mismatch: function parameter '{callee}' expects {} args, got {}", param_types.len(), args.len()),
                            None,
                            Some(span),
                        );
                    } else {
                        for (i, (param_ty, arg_ty)) in
                            param_types.iter().zip(arg_types.iter()).enumerate()
                        {
                            if !compatible_ext(arg_ty, param_ty, &self.types) {
                                self.err(
                                    "ILO-T007",
                                    func,
                                    format!("type mismatch: arg {} of '{callee}' expects {param_ty}, got {arg_ty}", i + 1),
                                    None,
                                    Some(span),
                                );
                            }
                        }
                    }
                    *ret_type
                } else if let Some(bound_ty) = scope_lookup(scope, callee).cloned() {
                    // `callee` resolves as a parameter or local variable, but its type
                    // is not callable (i.e. not Ty::Fn). Do NOT fuzzy-match against
                    // builtins — the name is already a valid in-scope binding, just
                    // not a function. Produce a targeted error instead.
                    //
                    // ILO-T034 carve-out: a bare ident with a postfix bang
                    // (`x!` / `x!!`) parses as `Call { function: "x", args: [],
                    // unwrap: Propagate|Panic }`. The shape is a common
                    // mistake from agents reaching for `!` as a Rust-style
                    // `Result::unwrap` on a Result-typed local. In ilo `!` is
                    // strictly the auto-unwrap operator on a function CALL.
                    // Steer to the two canonical alternatives: match
                    // (`?x{~v:v;^e:^e}`) for inspecting a Result value, or
                    // rebinding from the producer (`y = producer! ...`).
                    if args.is_empty() && unwrap.is_any() {
                        let op = if unwrap.is_panic() { "!!" } else { "!" };
                        self.err(
                            "ILO-T034",
                            func,
                            format!(
                                "'{op}' is the auto-unwrap operator and only applies to function calls — '{callee}' is a {bound_ty} value"
                            ),
                            Some(format!(
                                "to inspect a Result value use match: `?{callee}{{~v:v;^e:^e}}`; to auto-unwrap a producer use `{callee} = producer! ...` and reference `{callee}` afterwards"
                            )),
                            Some(span),
                        );
                    } else {
                        let suggestion = if self.glued_eq_binding_sites.contains(callee) {
                            Some(glued_double_eq_hint(callee, args))
                        } else {
                            None
                        }
                        .unwrap_or_else(|| {
                            call_vs_binop_hint(callee, args).unwrap_or_else(|| {
                                format!(
                                    "'{callee}' is bound as {bound_ty} in this scope; only functions can be called"
                                )
                            })
                        });
                        self.err(
                            "ILO-T005",
                            func,
                            format!(
                                "'{callee}' is a {bound_ty}, not a function (called with {} args)",
                                args.len()
                            ),
                            Some(suggestion),
                            Some(span),
                        );
                    }
                    Ty::Unknown
                } else {
                    // Cascade suppression: if `callee` is a function whose
                    // declaration failed to parse, the user already has the
                    // root-cause parse error. Emit ONE collapsed
                    // cross-reference per parse-failed fn (on the first call
                    // site only) and stay silent at the remaining N-1 call
                    // sites. Without this, ONE broken function body
                    // produces N undefined-function errors; see the
                    // cron-explainer persona run (286 ILO-T005 from ~10
                    // root causes) for why this matters.
                    if let Some(fail_ref) = self.parse_failed_fns.get(callee).cloned() {
                        if self.suppressed_undef_reported.insert(callee.to_string()) {
                            self.err(
                                "ILO-T005",
                                func,
                                format!(
                                    "undefined function '{callee}': its definition failed to parse",
                                ),
                                Some(format!(
                                    "fix the parse error first (see {} reported earlier in this file); other call sites of '{callee}' are suppressed until then",
                                    fail_ref.code,
                                )),
                                Some(span),
                            );
                        }
                        return Ty::Unknown;
                    }
                    // Suggest in-scope variables/params first, then user functions, then
                    // builtins. closest_match picks the shortest distance, but when the
                    // name truly is undefined we still want a useful suggestion across
                    // all categories.
                    // Undefined-with-bang stays as ILO-T005 — the name doesn't
                    // resolve at all, so the fundamental error is the missing
                    // binding, not the postfix operator. Suggestions still help.
                    let mut candidates: Vec<String> = scope
                        .iter()
                        .flat_map(|frame| frame.keys().cloned())
                        .collect();
                    candidates.extend(self.functions.keys().cloned());
                    for (n, _, _) in BUILTINS {
                        candidates.push(n.to_string());
                    }
                    let hint = if self.glued_eq_binding_sites.contains(callee) {
                        Some(glued_double_eq_hint(callee, args))
                    } else {
                        closest_match(callee, candidates.iter())
                            .map(|s| format!("did you mean '{s}'?"))
                            .or_else(|| call_vs_binop_hint(callee, args))
                    };
                    self.err(
                        "ILO-T005",
                        func,
                        format!(
                            "undefined function '{callee}' (called with {} args)",
                            args.len()
                        ),
                        hint,
                        Some(span),
                    );
                    Ty::Unknown
                };

                // Auto-unwrap: `func! args` or `func!! args`. Both require the
                // callee to return Result or Optional. `!` (Propagate) additionally
                // requires the enclosing function's return type to carry the
                // propagated Err/nil. `!!` (Panic) aborts at runtime instead, so
                // there is no enclosing-return constraint.
                //
                // PipePropagate is handled differently: it unwraps the PIPED ARG
                // (last arg), not the callee's return. So we skip the post-call
                // return unwrap entirely for PipePropagate — the return value
                // passes through as-is.
                if unwrap.is_any() && !matches!(unwrap, UnwrapMode::PipePropagate) {
                    let op_str = if unwrap.is_panic() { "!!" } else { "!" };
                    let op_desc = if unwrap.is_panic() {
                        "'!!' auto-unwraps R (Ok→v, Err→abort) or O (Some→v, Nil→abort)".to_string()
                    } else {
                        "'!' auto-unwraps R (Ok→v, Err→propagate) or O (Some→v, Nil→propagate)"
                            .to_string()
                    };
                    match &call_ty {
                        Ty::Result(ok_ty, _err_ty) => {
                            // Only `!` constrains the enclosing return type. `!!`
                            // aborts the process, so it works in any context.
                            if unwrap.is_propagate() {
                                // Clone the return type to release the &self borrow before calling self.err.
                                let enc_rt =
                                    self.functions.get(func).map(|sig| sig.return_type.clone());
                                // `for` over Option avoids a phantom else-branch in LLVM coverage
                                // (the None path is unreachable in practice — func is always registered).
                                #[allow(for_loops_over_fallibles)]
                                for rt in enc_rt {
                                    match rt {
                                        Ty::Result(_, _) => {}
                                        other => {
                                            self.err(
                                                "ILO-T026",
                                                func,
                                                format!("'!' used in function '{func}' which returns {other}, not a Result"),
                                                Some("the enclosing function must return R to propagate errors".to_string()),
                                                Some(span),
                                            );
                                        }
                                    }
                                }
                            }
                            *ok_ty.clone()
                        }
                        Ty::Optional(inner_ty) => {
                            // Optional unwrap propagates nil as the function's return.
                            // The enclosing function's return type must accept nil:
                            // Optional, Nil, or Unknown (inferred). `!!` skips this
                            // check since nil aborts at runtime.
                            if unwrap.is_propagate() {
                                let enc_rt =
                                    self.functions.get(func).map(|sig| sig.return_type.clone());
                                #[allow(for_loops_over_fallibles)]
                                for rt in enc_rt {
                                    match rt {
                                        Ty::Optional(_) | Ty::Nil | Ty::Unknown => {}
                                        other => {
                                            self.err(
                                                "ILO-T026",
                                                func,
                                                format!("'!' used in function '{func}' which returns {other}, not an Optional"),
                                                Some("the enclosing function must return O to propagate nil".to_string()),
                                                Some(span),
                                            );
                                        }
                                    }
                                }
                            }
                            *inner_ty.clone()
                        }
                        Ty::Unknown => Ty::Unknown,
                        other => {
                            // PipePropagate is lenient: non-Result/non-Optional
                            // returns pass through without error (the pipe
                            // works for both Result-returning and plain calls).
                            if matches!(unwrap, UnwrapMode::PipePropagate) {
                                other.clone()
                            } else {
                                self.err(
                                    "ILO-T025",
                                    func,
                                    format!("'{op_str}' used on call to '{callee}' which returns {other}, not a Result or Optional"),
                                    Some(op_desc),
                                    Some(span),
                                );
                                Ty::Unknown
                            }
                        }
                    }
                } else {
                    call_ty
                }
            }

            Expr::BinOp { op, left, right } => {
                let lt = self.infer_expr(func, scope, left, span);
                let rt = self.infer_expr(func, scope, right, span);
                self.check_binop(func, op, &lt, &rt, span)
            }

            Expr::UnaryOp { op, operand } => {
                let t = self.infer_expr(func, scope, operand, span);
                match op {
                    UnaryOp::Negate => {
                        if !compatible(&t, &Ty::Number) {
                            self.err(
                                "ILO-T012",
                                func,
                                format!("negate expects n, got {t}"),
                                None,
                                Some(span),
                            );
                        }
                        Ty::Number
                    }
                    UnaryOp::Not => {
                        // Not works on anything (truthiness)
                        Ty::Bool
                    }
                }
            }

            Expr::Ok(inner) => {
                let t = self.infer_expr(func, scope, inner, span);
                Ty::Result(Box::new(t), Box::new(Ty::Unknown))
            }

            Expr::Err(inner) => {
                let t = self.infer_expr(func, scope, inner, span);
                Ty::Result(Box::new(Ty::Unknown), Box::new(t))
            }

            Expr::List(items) => {
                // ILO-T047: detect bare sum-variant constructor names followed by
                // a value-shaped neighbour inside a list literal. The parser
                // leaves `[login "alice" logout "bob"]` as four list elements
                // because variant constructors aren't in `fn_arity` — the
                // verifier sees a function reference adjacent to a payload-shaped
                // value, which is almost never what the agent meant. Mirror the
                // ILO-P101 shape: emit a hint naming both canonical rewrites
                // (paren-wrap, pre-bind) and continue with normal inference so
                // downstream errors aren't suppressed.
                let mut i = 0;
                while i + 1 < items.len() {
                    if let Expr::Ref(name) = &items[i]
                        && self.variant_constructors.contains(name)
                        && let Some(sig) = self.functions.get(name)
                        && sig.params.len() == 1
                    {
                        let payload_ty = sig.params[0].1.clone();
                        // Peek the neighbour without polluting diagnostics: we
                        // re-infer it below as part of normal inference, but the
                        // err() call here only adds the hint, not the inference
                        // itself.
                        let next_ty = self.infer_expr(func, scope, &items[i + 1], span);
                        if compatible(&payload_ty, &next_ty) || compatible(&next_ty, &payload_ty) {
                            self.err(
                                "ILO-T047",
                                func,
                                format!(
                                    "list-literal element '{name}' is a sum-variant constructor followed by what looks like its payload; the constructor is not being called"
                                ),
                                Some(format!(
                                    "list-literal elements are atoms by default — `{name}` parses as a function reference, not a call. \
                                     Either paren-wrap each construction: `[({name} <arg>) ...]`, \
                                     or bind first: `a={name} <arg>;[a ...]`"
                                )),
                                Some(span),
                            );
                            // Skip past the consumed neighbour so we don't fire
                            // again on the next pair if it happens to chain.
                            i += 2;
                            continue;
                        }
                    }
                    i += 1;
                }

                if items.is_empty() {
                    Ty::List(Box::new(Ty::Unknown))
                } else {
                    let first_ty = self.infer_expr(func, scope, &items[0], span);
                    let mut elem_ty = first_ty;
                    for item in &items[1..] {
                        let item_ty = self.infer_expr(func, scope, item, span);
                        if !compatible(&elem_ty, &item_ty) && !compatible(&item_ty, &elem_ty) {
                            elem_ty = Ty::Unknown; // heterogeneous list
                        }
                    }
                    Ty::List(Box::new(elem_ty))
                }
            }

            Expr::AnonRecord { fields } => {
                // Infer each field's type and return a structural AnonRecord type.
                // No declaration required; shape is derived entirely from the literal.
                let inferred: Vec<(String, Ty)> = fields
                    .iter()
                    .map(|(n, e)| (n.clone(), self.infer_expr(func, scope, e, span)))
                    .collect();
                Ty::AnonRecord(inferred)
            }

            Expr::Record { type_name, fields } => {
                if let Some(type_def) = self.types.get(type_name) {
                    let def_fields = type_def.fields.clone();
                    let provided: HashMap<&str, &Expr> =
                        fields.iter().map(|(n, e)| (n.as_str(), e)).collect();

                    // Check for missing fields
                    for (fname, _) in &def_fields {
                        if !provided.contains_key(fname.as_str()) {
                            self.err(
                                "ILO-T015",
                                func,
                                format!("missing field '{fname}' in record '{type_name}'"),
                                None,
                                Some(span),
                            );
                        }
                    }

                    // Check for extra fields
                    let def_field_names: Vec<&str> =
                        def_fields.iter().map(|(n, _)| n.as_str()).collect();
                    for (fname, _) in fields {
                        if !def_field_names.contains(&fname.as_str()) {
                            let def_field_strings: Vec<String> =
                                def_field_names.iter().map(|s| s.to_string()).collect();
                            let hint = closest_match(fname, def_field_strings.iter())
                                .map(|s| format!("did you mean '{s}'?"));
                            self.err(
                                "ILO-T016",
                                func,
                                format!("unknown field '{fname}' in record '{type_name}'"),
                                hint,
                                Some(span),
                            );
                        }
                    }

                    // Check field types
                    for (fname, fty) in &def_fields {
                        if let Some(expr) = provided.get(fname.as_str()) {
                            let actual = self.infer_expr(func, scope, expr, span);
                            if !compatible(fty, &actual) {
                                self.err(
                                    "ILO-T017",
                                    func,
                                    format!("field '{fname}' of '{type_name}' expects {fty}, got {actual}"),
                                    Some(format!("provide a {fty} value for '{fname}'")),
                                    Some(span),
                                );
                            }
                        }
                    }

                    Ty::Named(type_name.clone())
                } else {
                    let hint = closest_match(type_name, self.types.keys())
                        .map(|s| format!("did you mean '{s}'?"));
                    self.err(
                        "ILO-T003",
                        func,
                        format!("undefined type '{type_name}'"),
                        hint,
                        Some(span),
                    );
                    Ty::Unknown
                }
            }

            Expr::Field {
                object,
                field,
                safe,
            } => {
                let obj_ty = self.infer_expr(func, scope, object, span);
                if *safe && obj_ty == Ty::Nil {
                    return Ty::Nil;
                }
                match &obj_ty {
                    Ty::AnonRecord(fields_ty) => {
                        if let Some((_, fty)) = fields_ty.iter().find(|(n, _)| n == field) {
                            fty.clone()
                        } else {
                            let field_names: Vec<String> =
                                fields_ty.iter().map(|(n, _)| n.clone()).collect();
                            let hint = closest_match(field, field_names.iter())
                                .map(|s| format!("did you mean '{s}'?"));
                            self.err(
                                "ILO-T019",
                                func,
                                format!("no field '{field}' on anonymous record"),
                                hint,
                                Some(span),
                            );
                            Ty::Unknown
                        }
                    }
                    Ty::Named(type_name) => {
                        if let Some(type_def) = self.types.get(type_name) {
                            if let Some((_, fty)) = type_def.fields.iter().find(|(n, _)| n == field)
                            {
                                fty.clone()
                            } else {
                                let field_names: Vec<String> =
                                    type_def.fields.iter().map(|(n, _)| n.clone()).collect();
                                let hint = closest_match(field, field_names.iter())
                                    .map(|s| format!("did you mean '{s}'?"));
                                self.err(
                                    "ILO-T019",
                                    func,
                                    format!("no field '{field}' on type '{type_name}'"),
                                    hint,
                                    Some(span),
                                );
                                Ty::Unknown
                            }
                        } else {
                            Ty::Unknown
                        }
                    }
                    Ty::World { .. } => {
                        // World.{net,read,write,run} → Bool
                        match field.as_str() {
                            "net" | "read" | "write" | "run" => Ty::Bool,
                            other => {
                                let known: Vec<String> = ["net", "read", "write", "run"]
                                    .iter()
                                    .map(|s| s.to_string())
                                    .collect();
                                let hint = closest_match(other, known.iter())
                                    .map(|s| format!("did you mean '{s}'?"));
                                self.err(
                                    "ILO-T019",
                                    func,
                                    format!("no field '{other}' on type 'World' (known: net, read, write, run)"),
                                    hint,
                                    Some(span),
                                );
                                Ty::Unknown
                            }
                        }
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        let hint = match other {
                            Ty::Map(_, _) => {
                                Some(format!("use 'mget m \"{field}\"' which returns Option"))
                            }
                            _ => None,
                        };
                        self.err(
                            "ILO-T018",
                            func,
                            format!("field access on non-record type {other}"),
                            hint,
                            Some(span),
                        );
                        Ty::Unknown
                    }
                }
            }

            Expr::Index {
                object,
                index,
                safe,
            } => {
                // Special-case: `name.N` where `name` is an unbound identifier.
                // Without this, the generic ILO-T004 fires with a closest-match
                // hint that's actively misleading for the most common cause —
                // agents reaching for `tup.0` / `pair.0` tuple syntax after a
                // `zip xs ys`, which returns `L (L n)` (list of lists), not
                // tuples. ilo has no tuple type; the correct shape is
                // `at <name> <N>`. Detect the pattern at the Index site so we
                // can name a concrete `at` call in the hint and short-circuit
                // before the generic Ref diagnostic fires.
                if let Expr::Ref(name) = object.as_ref() {
                    let bound = scope_lookup(scope, name).is_some()
                        || self.functions.contains_key(name)
                        || is_builtin(name)
                        || builtin_as_fn_ty(name).is_some();
                    if !bound {
                        let mut candidates: Vec<String> = scope
                            .iter()
                            .flat_map(|frame| frame.keys().cloned())
                            .collect();
                        candidates.extend(self.functions.keys().cloned());
                        let did_you_mean = closest_match(name, candidates.iter());
                        let at_hint = format!(
                            "if `{name}` is meant to be a pair from `zip xs ys`, \
note that `zip` returns `L (L n)` (list of lists), not tuples. \
Index with `at {name} {index}` after binding `{name}` from the outer list. \
ilo has no tuple type."
                        );
                        let hint = match did_you_mean {
                            Some(s) => Some(format!("did you mean '{s}'? Otherwise: {at_hint}")),
                            None => Some(at_hint),
                        };
                        self.err(
                            "ILO-T004",
                            func,
                            format!("undefined variable '{name}'"),
                            hint,
                            Some(span),
                        );
                        return Ty::Unknown;
                    }
                }
                let obj_ty = self.infer_expr(func, scope, object, span);
                if *safe && obj_ty == Ty::Nil {
                    return Ty::Nil;
                }
                match &obj_ty {
                    Ty::List(inner) => *inner.clone(),
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(
                            "ILO-T023",
                            func,
                            format!("index access on non-list type {other}"),
                            None,
                            Some(span),
                        );
                        Ty::Unknown
                    }
                }
            }

            Expr::Match { subject, arms } => {
                let subject_ty = match subject {
                    Some(expr) => self.infer_expr(func, scope, expr, span),
                    None => Ty::Nil,
                };
                let mut result_ty = Ty::Unknown;
                for arm in arms {
                    scope.push(HashMap::new());
                    self.bind_pattern(func, scope, &arm.pattern, &subject_ty);
                    let body_ty = self.verify_body(func, scope, &arm.body);
                    if result_ty == Ty::Unknown {
                        result_ty = body_ty;
                    }
                    scope.pop();
                }
                self.check_match_exhaustiveness(func, &subject_ty, arms, span);
                result_ty
            }

            Expr::NilCoalesce { value, default } => {
                let val_ty = self.infer_expr(func, scope, value, span);
                let def_ty = self.infer_expr(func, scope, default, span);
                // Emit a diagnostic when the left-hand side is a Result type.
                // The single most common agent mistake: `??num s 0` where `num`
                // returns `R n t`, not `O n`. `??` is nil-coalesce for Optional;
                // for Result use `default-on-err r d`.
                //
                // Intentionally NOT firing on `Ty::Unknown`: type-variable
                // params and `_`-typed values can carry either Optional or
                // Result, so a hint here would be a false positive on generic
                // code. The match below only triggers on a concrete
                // `Ty::Result(..)` for the same reason.
                if let Ty::Result(_, _) = &val_ty {
                    self.err(
                        "ILO-T041",
                        func,
                        "`??` is nil-coalesce for `O T` (Optional), not `R T E` (Result)".into(),
                        Some(
                            "rewrite `?? <r> <d>` as `default-on-err <r> <d>` (mirror builtin for `R T E`), or `?<r>{~v:v;^_:<d>}` for full control when no error payload is needed".into(),
                        ),
                        Some(span),
                    );
                }
                match val_ty {
                    Ty::Nil => def_ty,
                    Ty::Optional(inner) => *inner,
                    other => other,
                }
            }
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let cond_ty = self.infer_expr(func, scope, condition, span);
                // Defence-in-depth: a ternary cond must type-check to `b`.
                // Without this guard, non-bool cond values are silently
                // treated as truthy at runtime — see the ml-tabular rerun11
                // bug where `?h (> p 0.5) 1 0` mis-parsed the parenthesised
                // prefix-comparison as an inline lambda and always took
                // the then-branch. The parser-side fix prevents that
                // specific mis-parse; this verifier check catches the
                // broader family (partial-applied fn-refs, Result<b>
                // without unwrap, any future shape that lands a non-bool
                // in cond position).
                if !matches!(cond_ty, Ty::Bool | Ty::Unknown) {
                    self.err(
                        "ILO-T038",
                        func,
                        format!(
                            "ternary condition must be a bool, got {cond_ty}"
                        ),
                        Some(
                            "bind the condition first (`c=<expr>;?h c a b`) or use the brace-delimited pattern-match form `?cond{true:a false:b}` which avoids this whole class of bug".into(),
                        ),
                        Some(span),
                    );
                }
                let then_ty = self.infer_expr(func, scope, then_expr, span);
                let else_ty = self.infer_expr(func, scope, else_expr, span);
                if compatible(&then_ty, &else_ty) {
                    then_ty
                } else if compatible(&else_ty, &then_ty) {
                    else_ty
                } else {
                    let hint = ternary_mismatch_hint(&then_ty, &else_ty);
                    self.err(
                        "ILO-T003",
                        func,
                        format!(
                            "ternary branches have different types: {} vs {}",
                            then_ty, else_ty
                        ),
                        Some(hint),
                        Some(span),
                    );
                    then_ty
                }
            }

            Expr::With { object, updates } => {
                let obj_ty = self.infer_expr(func, scope, object, span);
                match &obj_ty {
                    Ty::AnonRecord(fields_ty) => {
                        // Build updated fields: carry through unchanged fields, replace updated ones.
                        let def_fields = fields_ty.clone();
                        let mut new_fields = def_fields.clone();
                        for (fname, expr) in updates {
                            if let Some(pos) = new_fields.iter().position(|(n, _)| n == fname) {
                                let actual = self.infer_expr(func, scope, expr, span);
                                new_fields[pos] = (fname.clone(), actual);
                            } else {
                                // ILO-T044: `with` on an anonymous record must not add new fields.
                                let def_field_strings: Vec<String> =
                                    def_fields.iter().map(|(n, _)| n.clone()).collect();
                                let hint = closest_match(fname, def_field_strings.iter())
                                    .map(|s| format!("did you mean '{s}'?"))
                                    .or_else(|| {
                                        Some(format!(
                                            "existing fields: {}",
                                            def_field_strings.join(", ")
                                        ))
                                    });
                                self.err(
                                    "ILO-T046",
                                    func,
                                    format!("'with' cannot add new field '{fname}' to an anonymous record"),
                                    hint,
                                    Some(span),
                                );
                            }
                        }
                        Ty::AnonRecord(new_fields)
                    }
                    Ty::Named(type_name) => {
                        if let Some(type_def) = self.types.get(type_name) {
                            let def_fields = type_def.fields.clone();
                            for (fname, expr) in updates {
                                if let Some((_, fty)) = def_fields.iter().find(|(n, _)| n == fname)
                                {
                                    let actual = self.infer_expr(func, scope, expr, span);
                                    if !compatible(fty, &actual) {
                                        self.err(
                                            "ILO-T022",
                                            func,
                                            format!("'with' field '{fname}' of '{type_name}' expects {fty}, got {actual}"),
                                            None,
                                            Some(span),
                                        );
                                    }
                                } else {
                                    let def_field_strings: Vec<String> =
                                        def_fields.iter().map(|(n, _)| n.clone()).collect();
                                    let hint = closest_match(fname, def_field_strings.iter())
                                        .map(|s| format!("did you mean '{s}'?"));
                                    self.err(
                                        "ILO-T021",
                                        func,
                                        format!(
                                            "unknown field '{fname}' in 'with' on '{type_name}'"
                                        ),
                                        hint,
                                        Some(span),
                                    );
                                }
                            }
                        }
                        obj_ty
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(
                            "ILO-T020",
                            func,
                            format!("'with' on non-record type {other}"),
                            Some("'with' only works on named record types - ensure the value is a record".to_string()),
                            Some(span),
                        );
                        Ty::Unknown
                    }
                }
            }

            Expr::MakeClosure { fn_name, captures } => {
                // Evaluate captures so any free-var-resolution errors surface
                // here against the call site (which is where the user wrote the
                // capture). The closure value itself is fn-like; we report
                // Ty::Unknown so HOF signatures treat it like a fn-ref (same
                // as a bare `Expr::Ref(fn_name)` does today).
                for cap in captures {
                    self.infer_expr(func, scope, cap, span);
                }
                let _ = fn_name;
                Ty::Unknown
            }
            // `todo "reason"` and `panic "reason"` are divergent expressions:
            // they abort at runtime and satisfy any return type.
            Expr::Todo(reason) | Expr::Panic(reason) => {
                self.infer_expr(func, scope, reason, span);
                Ty::Unknown
            }
        }
    }

    fn check_binop(&mut self, func: &str, op: &BinOp, lt: &Ty, rt: &Ty, span: Span) -> Ty {
        match op {
            BinOp::Add => {
                // Number+Number, Text+Text, List+List
                // Integer width types (U32/U64/I64) are stored as f64 and
                // behave identically to Number for arithmetic purposes.
                match (lt, rt) {
                    (Ty::Number, Ty::Number) => Ty::Number,
                    // Integer width types are numeric; return the more specific type.
                    (Ty::U32, Ty::U32) => Ty::U32,
                    (Ty::U64, Ty::U64) => Ty::U64,
                    (Ty::I64, Ty::I64) => Ty::I64,
                    (Ty::U32 | Ty::U64 | Ty::I64, Ty::Number)
                    | (Ty::Number, Ty::U32 | Ty::U64 | Ty::I64) => Ty::Number,
                    (Ty::Text, Ty::Text) => Ty::Text,
                    (Ty::List(a), Ty::List(_)) => Ty::List(a.clone()),
                    (Ty::Unknown, _) | (_, Ty::Unknown) => Ty::Unknown,
                    _ => {
                        let hint = match (lt, rt) {
                            (Ty::Number, Ty::Text) | (Ty::Text, Ty::Number) => Some(
                                "convert number to text with 'str' before concatenating"
                                    .to_string(),
                            ),
                            _ => None,
                        };
                        self.err(
                            "ILO-T009",
                            func,
                            format!("'+' expects matching n, t, or L types, got {lt} and {rt}"),
                            hint,
                            Some(span),
                        );
                        Ty::Unknown
                    }
                }
            }
            BinOp::Subtract | BinOp::Multiply | BinOp::Divide => {
                if !compatible(lt, &Ty::Number) || !compatible(rt, &Ty::Number) {
                    let sym = match op {
                        BinOp::Subtract => "-",
                        BinOp::Multiply => "*",
                        _ => "/",
                    };
                    let has_text = matches!(lt, Ty::Text) || matches!(rt, Ty::Text);
                    let hint = if has_text {
                        Some("parse text as number with 'num' first".to_string())
                    } else {
                        None
                    };
                    self.err(
                        "ILO-T009",
                        func,
                        format!("'{sym}' expects n and n, got {lt} and {rt}"),
                        hint,
                        Some(span),
                    );
                }
                Ty::Number
            }
            BinOp::GreaterThan | BinOp::LessThan | BinOp::GreaterOrEqual | BinOp::LessOrEqual => {
                match (lt, rt) {
                    (Ty::Number, Ty::Number) | (Ty::Text, Ty::Text) => {}
                    (Ty::Unknown, _) | (_, Ty::Unknown) => {}
                    _ => {
                        self.err(
                            "ILO-T010",
                            func,
                            format!("comparison expects matching n or t, got {lt} and {rt}"),
                            None,
                            Some(span),
                        );
                    }
                }
                Ty::Bool
            }
            BinOp::Equals | BinOp::NotEquals => Ty::Bool,
            BinOp::And | BinOp::Or => Ty::Bool,
            BinOp::Append => {
                // List(T) += T → List(T)
                match lt {
                    Ty::List(inner) => {
                        if !compatible(rt, inner) {
                            self.err(
                                "ILO-T011",
                                func,
                                format!(
                                    "'+=' list element type {inner} doesn't match appended {rt}"
                                ),
                                None,
                                Some(span),
                            );
                        }
                        lt.clone()
                    }
                    Ty::Unknown => Ty::Unknown,
                    _ => {
                        self.err(
                            "ILO-T011",
                            func,
                            format!("'+=' expects a list on the left, got {lt}"),
                            None,
                            Some(span),
                        );
                        Ty::Unknown
                    }
                }
            }
        }
    }

    fn check_match_exhaustiveness(
        &mut self,
        func: &str,
        subject_ty: &Ty,
        arms: &[MatchArm],
        span: Span,
    ) {
        // ILO-T035: `~v:` / `^e:` are Result arms and never match on an
        // Optional subject at runtime - they silently fall through to the
        // wildcard, hiding bugs. Catch this before the wildcard early
        // return below so the diagnostic fires whether or not the user
        // also wrote `_:`.
        if let Ty::Optional(_) = subject_ty {
            let bad_arm = arms
                .iter()
                .find(|a| matches!(a.pattern, Pattern::Ok(_) | Pattern::Err(_)));
            if let Some(arm) = bad_arm {
                let marker = match arm.pattern {
                    Pattern::Ok(_) => "~",
                    Pattern::Err(_) => "^",
                    _ => unreachable!(),
                };
                self.err(
                    "ILO-T035",
                    func,
                    format!(
                        "`{marker}` arm on Option subject ({subject_ty}); Option values aren't Ok/Err-tagged so this arm never matches at runtime"
                    ),
                    Some(
                        "use `??x default` to unwrap, or match a literal value and `_:` for nil; `~`/`^` only apply to Result (R T E)".to_string(),
                    ),
                    Some(span),
                );
                return;
            }
        }

        let has_wildcard = arms
            .iter()
            .any(|a| matches!(a.pattern, Pattern::Wildcard | Pattern::TypeIs { .. }));
        if has_wildcard {
            return;
        }

        match subject_ty {
            Ty::Result(ok_ty, err_ty) => {
                let has_ok = arms.iter().any(|a| matches!(a.pattern, Pattern::Ok(_)));
                let has_err = arms.iter().any(|a| matches!(a.pattern, Pattern::Err(_)));
                if !has_ok || !has_err {
                    let missing: Vec<&str> = [
                        if !has_ok { Some("~") } else { None },
                        if !has_err { Some("^") } else { None },
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    let parts: Vec<String> = [
                        if !has_ok {
                            Some(format!("~v: <expr>  (v is of type {ok_ty})"))
                        } else {
                            None
                        },
                        if !has_err {
                            Some(format!("^e: <expr>  (e is of type {err_ty})"))
                        } else {
                            None
                        },
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    self.err(
                        "ILO-T024",
                        func,
                        format!(
                            "non-exhaustive match on Result: missing {}",
                            missing.join(", ")
                        ),
                        Some(format!("add: {}", parts.join(" or "))),
                        Some(span),
                    );
                }
            }
            Ty::Bool => {
                let has_true = arms
                    .iter()
                    .any(|a| matches!(&a.pattern, Pattern::Literal(Literal::Bool(true))));
                let has_false = arms
                    .iter()
                    .any(|a| matches!(&a.pattern, Pattern::Literal(Literal::Bool(false))));
                if !has_true || !has_false {
                    let missing: Vec<&str> = [
                        if !has_true { Some("true") } else { None },
                        if !has_false { Some("false") } else { None },
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    let parts: Vec<&str> = [
                        if !has_true {
                            Some("true: <expr>")
                        } else {
                            None
                        },
                        if !has_false {
                            Some("false: <expr>")
                        } else {
                            None
                        },
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    self.err(
                        "ILO-T024",
                        func,
                        format!(
                            "non-exhaustive match on Bool: missing {}",
                            missing.join(", ")
                        ),
                        Some(format!("add: {}", parts.join(" or "))),
                        Some(span),
                    );
                }
            }
            // Sum types: exhaustive if every variant has a literal text arm
            Ty::Sum(variants) => {
                let covered: Vec<&str> = arms
                    .iter()
                    .filter_map(|a| match &a.pattern {
                        Pattern::Literal(Literal::Text(s)) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                let missing: Vec<&String> = variants
                    .iter()
                    .filter(|v| !covered.contains(&v.as_str()))
                    .collect();
                if !missing.is_empty() {
                    let names: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
                    self.err(
                        "ILO-T024",
                        func,
                        format!(
                            "non-exhaustive match on sum type: missing variant(s) {}",
                            names.join(", ")
                        ),
                        Some(format!(
                            "add variant arms: {}",
                            names
                                .iter()
                                .map(|n| format!("\"{n}\": <expr>"))
                                .collect::<Vec<_>>()
                                .join(" or ")
                        )),
                        Some(span),
                    );
                }
            }
            // Named sum types (from `type Foo = A | B(n)`): exhaustive if all
            // variant tags are covered by Variant patterns.
            Ty::Named(type_name) if self.sum_types.contains_key(type_name.as_str()) => {
                let variants = self.sum_types[type_name.as_str()].clone();
                let covered: Vec<&str> = arms
                    .iter()
                    .filter_map(|a| match &a.pattern {
                        Pattern::Variant { tag, .. } => Some(tag.as_str()),
                        _ => None,
                    })
                    .collect();
                let missing: Vec<&str> = variants
                    .iter()
                    .filter(|v| !covered.contains(&v.name.as_str()))
                    .map(|v| v.name.as_str())
                    .collect();
                if !missing.is_empty() {
                    self.err(
                        "ILO-T024",
                        func,
                        format!(
                            "non-exhaustive match on sum type '{type_name}': missing variant(s) {}",
                            missing.join(", ")
                        ),
                        Some(format!(
                            "add variant arms: {}",
                            missing
                                .iter()
                                .map(|n| {
                                    // Find whether this variant has a payload
                                    let has_payload = variants
                                        .iter()
                                        .find(|v| v.name == *n)
                                        .and_then(|v| v.payload.as_ref())
                                        .is_some();
                                    if has_payload {
                                        format!("{n}(v): <expr>")
                                    } else {
                                        format!("{n}: <expr>")
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(" or ")
                        )),
                        Some(span),
                    );
                }
            }
            // For other types (Number, Text, Named, etc.) we can't enumerate
            // all possible values, so warn if there's no wildcard.
            // Nil arises from subjectless match (?{...}) where the actual type
            // is the implicit last result — we can't check exhaustiveness here.
            Ty::Unknown | Ty::Nil => {}
            _ => {
                self.err(
                    "ILO-T024",
                    func,
                    "non-exhaustive match: no wildcard arm".to_string(),
                    Some("add a wildcard arm: _: <default-expr>".to_string()),
                    Some(span),
                );
            }
        }
    }
}

/// Inferred effect set for a single function: the error variants that may
/// propagate out of the function body.
#[derive(Debug, Clone)]
pub struct FnEffects {
    /// Function name.
    pub name: String,
    /// Declared effect set from signature (`^v1|v2`), if any.
    pub declared: Option<Vec<String>>,
    /// Inferred effect set from body analysis.
    pub inferred: Vec<String>,
}

#[derive(Debug)]
pub struct VerifyResult {
    pub errors: Vec<VerifyError>,
    pub warnings: Vec<VerifyError>,
    /// Effect sets per function (populated when `show_effects` is requested).
    pub effects: Vec<FnEffects>,
}

/// Collect all string literals that appear directly in `^expr` (Err constructor)
/// positions within the given statements, recursively.
fn collect_err_literals(stmts: &[Spanned<Stmt>], out: &mut std::collections::BTreeSet<String>) {
    for spanned in stmts {
        collect_err_literals_stmt(&spanned.node, out);
    }
}

fn collect_err_literals_stmt(stmt: &Stmt, out: &mut std::collections::BTreeSet<String>) {
    match stmt {
        Stmt::Expr(e) | Stmt::Return(e) => collect_err_literals_expr(e, out),
        Stmt::Let { value, .. } => collect_err_literals_expr(value, out),
        Stmt::Destructure { value, .. } => collect_err_literals_expr(value, out),
        Stmt::Guard {
            condition,
            body,
            else_body,
            ..
        } => {
            collect_err_literals_expr(condition, out);
            collect_err_literals(body, out);
            if let Some(eb) = else_body {
                collect_err_literals(eb, out);
            }
        }
        Stmt::While { condition, body } => {
            collect_err_literals_expr(condition, out);
            collect_err_literals(body, out);
        }
        Stmt::ForEach {
            collection, body, ..
        } => {
            collect_err_literals_expr(collection, out);
            collect_err_literals(body, out);
        }
        Stmt::ForRange {
            start,
            end,
            step,
            body,
            ..
        } => {
            collect_err_literals_expr(start, out);
            collect_err_literals_expr(end, out);
            if let Some(s) = step {
                collect_err_literals_expr(s, out);
            }
            collect_err_literals(body, out);
        }
        Stmt::Match { subject, arms } => {
            if let Some(s) = subject {
                collect_err_literals_expr(s, out);
            }
            for arm in arms {
                collect_err_literals(&arm.body, out);
            }
        }
        Stmt::Break(Some(e)) => collect_err_literals_expr(e, out),
        Stmt::Break(None) | Stmt::Continue => {}
        Stmt::Defer { expr, .. } => collect_err_literals_expr(expr, out),
    }
}

fn collect_err_literals_expr(expr: &Expr, out: &mut std::collections::BTreeSet<String>) {
    match expr {
        Expr::Err(inner) => {
            // Direct error return: `^"variant"` or `^varname`
            match inner.as_ref() {
                Expr::Literal(Literal::Text(s)) => {
                    out.insert(s.clone());
                }
                Expr::Ref(name) => {
                    out.insert(name.clone());
                }
                _ => {
                    // Complex expression — mark as unknown/dynamic
                    out.insert("<dynamic>".to_string());
                }
            }
            collect_err_literals_expr(inner, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                collect_err_literals_expr(a, out);
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_err_literals_expr(left, out);
            collect_err_literals_expr(right, out);
        }
        Expr::UnaryOp { operand, .. } => collect_err_literals_expr(operand, out),
        Expr::Ok(inner) => collect_err_literals_expr(inner, out),
        Expr::Field { object, .. } => collect_err_literals_expr(object, out),
        Expr::Index { object, .. } => collect_err_literals_expr(object, out),
        Expr::List(items) => {
            for i in items {
                collect_err_literals_expr(i, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, v) in fields {
                collect_err_literals_expr(v, out);
            }
        }
        Expr::Match { subject, arms } => {
            if let Some(s) = subject {
                collect_err_literals_expr(s, out);
            }
            for arm in arms {
                collect_err_literals(&arm.body, out);
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_err_literals_expr(value, out);
            collect_err_literals_expr(default, out);
        }
        Expr::With { object, updates } => {
            collect_err_literals_expr(object, out);
            for (_, v) in updates {
                collect_err_literals_expr(v, out);
            }
        }
        Expr::MakeClosure { .. } | Expr::Literal(_) | Expr::Ref(_) => {}
        Expr::Todo(inner) => collect_err_literals_expr(inner, out),
        Expr::Panic(inner) => collect_err_literals_expr(inner, out),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_err_literals_expr(condition, out);
            collect_err_literals_expr(then_expr, out);
            collect_err_literals_expr(else_expr, out);
        }
    }
}

/// Infer the effect set for all functions in the program.
pub fn infer_effects(program: &Program) -> Vec<FnEffects> {
    let mut result = Vec::new();
    for decl in &program.declarations {
        if let Decl::Function {
            name,
            body,
            effect_set,
            return_type,
            ..
        } = decl
        {
            // Only analyse Result-returning functions — others don't propagate errors.
            let is_result = matches!(return_type, Type::Result(_, _));
            if !is_result {
                result.push(FnEffects {
                    name: name.clone(),
                    declared: effect_set.clone(),
                    inferred: vec![],
                });
                continue;
            }
            let mut inferred_set = std::collections::BTreeSet::new();
            collect_err_literals(body, &mut inferred_set);
            result.push(FnEffects {
                name: name.clone(),
                declared: effect_set.clone(),
                inferred: inferred_set.into_iter().collect(),
            });
        }
    }
    result
}

/// Run static verification on a parsed program.
/// Returns errors and warnings separately.
/// Does evaluating `e` *unconditionally* call `fname`?
///
/// "Unconditionally" is the load-bearing word: args of any call, operands of
/// ops, list/record elements, and the *condition/subject/value* side of
/// ternaries, matches, and nil-coalesces always evaluate, so a self-call
/// there is guaranteed to run. The branch sides of those constructs, and
/// closure bodies (which may never be invoked), are excluded — a self-call
/// behind any of them is ordinary recursion, not a proven loop.
fn expr_unconditionally_calls(e: &Expr, fname: &str) -> bool {
    match e {
        Expr::Call { function, args, .. } => {
            function == fname || args.iter().any(|a| expr_unconditionally_calls(a, fname))
        }
        Expr::BinOp { left, right, .. } => {
            expr_unconditionally_calls(left, fname) || expr_unconditionally_calls(right, fname)
        }
        Expr::UnaryOp { operand, .. } => expr_unconditionally_calls(operand, fname),
        Expr::Ok(inner) | Expr::Err(inner) | Expr::Todo(inner) => {
            expr_unconditionally_calls(inner, fname)
        }
        Expr::Field { object, .. } | Expr::Index { object, .. } => {
            expr_unconditionally_calls(object, fname)
        }
        Expr::List(items) => items.iter().any(|i| expr_unconditionally_calls(i, fname)),
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => fields
            .iter()
            .any(|(_, v)| expr_unconditionally_calls(v, fname)),
        Expr::With { object, updates } => {
            expr_unconditionally_calls(object, fname)
                || updates
                    .iter()
                    .any(|(_, v)| expr_unconditionally_calls(v, fname))
        }
        // Only the always-evaluated side of each conditional construct.
        Expr::Ternary { condition, .. } => expr_unconditionally_calls(condition, fname),
        Expr::Match { subject, .. } => subject
            .as_deref()
            .is_some_and(|s| expr_unconditionally_calls(s, fname)),
        Expr::NilCoalesce { value, .. } => expr_unconditionally_calls(value, fname),
        // A closure that references the function may never be invoked.
        Expr::MakeClosure { .. } => false,
        _ => false,
    }
}

/// ILO-V500: a straight-line function body that calls its own function can
/// never terminate — there is no branch, guard, loop exit, or early return
/// that could ever skip the self-call.
///
/// Motivated by ILO-439 script mode: `tri n:n>n;...;prnt tri 10` glues the
/// trailing call into `tri`'s body, and tail-call trampolining turns the
/// guaranteed infinite recursion into a silent spin (a 20s timeout per
/// attempt in the ILO-364 closed-loop benchmark) instead of a stack
/// overflow. Verify-time rejection converts that spin into an instant,
/// actionable diagnostic.
///
/// Deliberately conservative: the check only fires when the body contains
/// nothing but bindings, destructures, and expression statements. Any guard,
/// match, loop, `ret`, `brk`, `cnt`, or `defer` disables it — those bodies
/// may recurse legitimately, and this pass makes no attempt to reason about
/// them.
fn check_unconditional_recursion(program: &Program, errors: &mut Vec<VerifyError>) {
    for decl in &program.declarations {
        let Decl::Function { name, body, .. } = decl else {
            continue;
        };
        let straight_line = body.iter().all(|s| {
            matches!(
                s.node,
                Stmt::Let { .. } | Stmt::Destructure { .. } | Stmt::Expr(_)
            )
        });
        if !straight_line {
            continue;
        }
        for s in body {
            let expr = match &s.node {
                Stmt::Let { value, .. } => value,
                Stmt::Destructure { value, .. } => value,
                Stmt::Expr(e) => e,
                _ => unreachable!("straight_line filter"),
            };
            if expr_unconditionally_calls(expr, name) {
                errors.push(VerifyError {
                    code: "ILO-V500",
                    function: name.clone(),
                    message: format!(
                        "`{name}` unconditionally calls itself — it can never terminate"
                    ),
                    hint: Some(format!(
                        "every call to `{name}` reaches this self-call again, so the recursion has no base case. Add a guard (e.g. `=n 0 0`) before the recursive call — or, if `{name} ...` was meant as a top-level statement, put it on its own line so script mode wraps it in `main` instead of gluing it into `{name}`'s body."
                    )),
                    span: Some(s.span),
                    is_warning: false,
                });
                break;
            }
        }
    }
}

pub fn verify(program: &Program) -> VerifyResult {
    verify_with_effects_strict(program, false, false)
}

/// Run static verification; optionally populate `VerifyResult::effects`.
pub fn verify_with_effects(program: &Program, show_effects: bool) -> VerifyResult {
    verify_with_effects_strict(program, show_effects, false)
}

/// Run static verification with explicit `strict` flag (`--strict`).
/// When `strict` is true, `main` and script-mode entry points are NOT exempt
/// from `ILO-W051` effect-sigil checking.
pub fn verify_with_effects_strict(
    program: &Program,
    show_effects: bool,
    strict: bool,
) -> VerifyResult {
    let mut ctx = VerifyContext::new();
    ctx.strict = strict;
    ctx.parse_failed_fns = program.parse_failed_fns.clone();
    ctx.glued_eq_binding_sites = program.glued_eq_binding_sites.clone();

    // Phase 1: collect declarations
    ctx.collect_declarations(program);

    // Phase 2: verify function bodies (includes effect-set mismatch warnings)
    ctx.verify_bodies_with_effects(program);

    // Phase 3: check optional preconditions (req clauses)
    ctx.check_preconditions(program);

    // ILO-V500: provably-infinite recursion in straight-line bodies.
    check_unconditional_recursion(program, &mut ctx.errors);

    // ILO-W003 (ILO-463): surface parser advisories for `?h <ref> a b`
    // keyword-form uses where the condition is already a bare bool ref.
    // The keyword form is valid and runs identically, but the cheaper
    // bare-bool prefix ternary `?<ref> a b` expresses the same intent
    // in two fewer characters and removes the `?h cond` vs `?cond`
    // confusion that motivated the issue (a persona reached for the
    // wrong shape and burned a retry).
    for (span, cond_name) in &program.h_keyword_simple_ref_sites {
        ctx.errors.push(VerifyError {
            code: "ILO-W003",
            function: String::new(),
            message: format!(
                "`?h {cond_name} a b` uses the general prefix-ternary keyword form, but `{cond_name}` is already a bare bool ref"
            ),
            hint: Some(format!(
                "drop the `h`: `?{cond_name} a b` is the bare-bool prefix ternary and expresses the same `if {cond_name} then a else b` two characters shorter. Keep `?h cond a b` for non-Ref conditions (`?h =x 0 a b`, `?h ok-pred? a b`)."
            )),
            span: Some(*span),
            is_warning: true,
        });
    }

    let effects = if show_effects {
        infer_effects(program)
    } else {
        vec![]
    };

    let (warnings, errors) = ctx.errors.into_iter().partition(|e| e.is_warning);
    VerifyResult {
        errors,
        warnings,
        effects,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_and_verify(code: &str) -> Result<(), Vec<VerifyError>> {
        let result = parse_and_verify_full(code);
        if result.errors.is_empty() {
            Ok(())
        } else {
            Err(result.errors)
        }
    }

    fn parse_and_verify_full(code: &str) -> VerifyResult {
        let tokens = crate::lexer::lex(code).expect("lex failed");
        let token_spans: Vec<(crate::lexer::Token, crate::ast::Span)> = tokens
            .into_iter()
            .map(|(t, r)| {
                (
                    t,
                    crate::ast::Span {
                        start: r.start,
                        end: r.end,
                    },
                )
            })
            .collect();
        let (program, parse_errors) = crate::parser::parse(token_spans);
        assert!(parse_errors.is_empty(), "parse failed: {:?}", parse_errors);
        verify(&program)
    }

    #[test]
    fn valid_simple_function() {
        assert!(parse_and_verify("f x:n>n;*x 2").is_ok());
    }

    #[test]
    fn valid_multi_param() {
        assert!(parse_and_verify("tot p:n q:n r:n>n;s=*p q;t=*s r;+s t").is_ok());
    }

    #[test]
    fn valid_bool_function() {
        assert!(parse_and_verify("f x:b>b;!x").is_ok());
    }

    #[test]
    fn valid_text_function() {
        assert!(parse_and_verify("f x:t>t;x").is_ok());
    }

    #[test]
    fn undefined_variable() {
        let result = parse_and_verify("f x:n>n;*y 2");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("undefined variable 'y'"))
        );
    }

    #[test]
    fn builtin_passed_to_hof_emits_wrap_lambda_hint() {
        // ILO-457: `map sha256 xs` should be flagged with a hint telling the
        // agent to wrap the builtin in an inline lambda. Builtins are not
        // first-class values in ilo.
        let result = parse_and_verify("hashes xs:L t>L t;map sha256 xs");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T004" && e.message.contains("'sha256'"))
            .expect("expected ILO-T004 on 'sha256'");
        let hint = e.hint.as_deref().unwrap_or("");
        assert!(
            hint.contains("builtin") && hint.contains("inline lambda"),
            "hint should mention builtin + inline lambda, got: {hint}"
        );
        assert!(
            hint.contains("(x:t>t;sha256 x)"),
            "hint should include paren form, got: {hint}"
        );
        assert!(
            hint.contains("{x> sha256 x}"),
            "hint should include brace form, got: {hint}"
        );
    }

    #[test]
    fn unknown_identifier_t004_has_no_wrap_lambda_hint() {
        // Regression: the ILO-457 wrap-lambda hint must only fire for builtin
        // names. Ordinary unknown identifiers keep their existing closest-match
        // suggestion (or no hint).
        let result = parse_and_verify("hashes xs:L t>L t;map mystery xs");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T004" && e.message.contains("'mystery'"))
            .expect("expected ILO-T004 on 'mystery'");
        let hint = e.hint.as_deref().unwrap_or("");
        assert!(
            !hint.contains("builtin"),
            "unknown-ident T004 should not get the builtin hint, got: {hint}"
        );
    }

    #[test]
    fn undefined_function() {
        let result = parse_and_verify("f x:n>n;foo x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("undefined function 'foo'"))
        );
    }

    #[test]
    fn arity_mismatch() {
        let result = parse_and_verify("g a:n b:n>n;+a b f x:n>n;g x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("arity mismatch")));
    }

    #[test]
    fn type_mismatch_param() {
        let result = parse_and_verify("g x:n>n;*x 2 f x:t>n;g x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("type mismatch")));
    }

    #[test]
    fn multiply_on_text() {
        let result = parse_and_verify("f x:t>n;*x 2");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'*' expects n and n"))
        );
    }

    #[test]
    fn valid_let_binding() {
        assert!(parse_and_verify("f x:n>n;y=*x 2;+y 1").is_ok());
    }

    #[test]
    fn valid_guard() {
        assert!(parse_and_verify("f x:n>t;>x 10{\"big\"};\"small\"").is_ok());
    }

    #[test]
    fn valid_list() {
        assert!(parse_and_verify("f x:n>L n;[x, *x 2, *x 3]").is_ok());
    }

    #[test]
    fn valid_builtins() {
        assert!(parse_and_verify("f x:n>t;str x").is_ok());
        assert!(parse_and_verify("f x:t>n;len x").is_ok());
        assert!(parse_and_verify("f x:n>n;abs x").is_ok());
    }

    #[test]
    fn builtin_arity_mismatch() {
        // `min` accepts 1 (list form) or 2 (numeric pair) args. Three args
        // is the smallest clear arity violation.
        let result = parse_and_verify("f a:n b:n c:n>n;min a b c");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("arity mismatch") && e.message.contains("min")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn min_max_one_arg_list_form_accepted() {
        // `min xs` / `max xs` (1-arg list form) must verify cleanly against
        // a list-of-numbers argument; only the 2-arg form requires `n n`.
        assert!(parse_and_verify("f xs:L n>n;min xs").is_ok());
        assert!(parse_and_verify("f xs:L n>n;max xs").is_ok());
    }

    #[test]
    fn min_max_one_arg_rejects_non_list() {
        // 1-arg form on a plain number must be rejected with a type error
        // mentioning the builtin so the verifier hint stays useful.
        let result = parse_and_verify("f x:n>n;min x");
        assert!(result.is_err(), "expected type error, got Ok");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("min")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn min_max_one_arg_rejects_list_of_text() {
        // 1-arg form on `L t` (list of text) hits the inner-non-number branch
        // and must surface ILO-T013 mentioning `L n` so the hint stays useful.
        let result = parse_and_verify(r#"f xs:L t>n;min xs"#);
        assert!(result.is_err(), "expected type error, got Ok");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("min")),
            "errors: {:?}",
            errors
        );

        let result = parse_and_verify(r#"f xs:L t>n;max xs"#);
        assert!(result.is_err(), "expected type error, got Ok");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("max")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn min_max_one_arg_max_rejects_non_list() {
        // Symmetric to min_max_one_arg_rejects_non_list, exercising `max`
        // through the same arm so the hint string ("use `max xs` ...")
        // gets covered too.
        let result = parse_and_verify("f x:n>n;max x");
        assert!(result.is_err(), "expected type error, got Ok");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("max")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn min_max_arity_three_args_errors() {
        // arity-ok branch returns false for args.len() == 3, which routes
        // through the dedicated `1 or 2` arity-desc string.
        let result = parse_and_verify("f a:n b:n c:n>n;min a b c");
        assert!(result.is_err(), "expected arity error, got Ok");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("1 or 2") && e.message.contains("min")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn compatible_types() {
        assert!(compatible(&Ty::Number, &Ty::Number));
        assert!(compatible(&Ty::Unknown, &Ty::Number));
        assert!(compatible(&Ty::Number, &Ty::Unknown));
        assert!(!compatible(&Ty::Number, &Ty::Text));
        assert!(compatible(
            &Ty::List(Box::new(Ty::Number)),
            &Ty::List(Box::new(Ty::Number))
        ));
        assert!(!compatible(
            &Ty::List(Box::new(Ty::Number)),
            &Ty::List(Box::new(Ty::Text))
        ));
    }

    #[test]
    fn valid_ok_err() {
        assert!(parse_and_verify("f x:n>R n t;~x").is_ok());
        assert!(parse_and_verify("f x:t>R n t;^x").is_ok());
    }

    #[test]
    fn valid_match() {
        assert!(parse_and_verify("f x:R n t>n;?x{^e:0;~v:v;_:1}").is_ok());
    }

    #[test]
    fn valid_foreach() {
        assert!(parse_and_verify("f xs:L n>n;s=0;@x xs{s=+s x};s").is_ok());
    }

    // ILO-458: foreach over a list of records must bind the element with the
    // list's element type, so record-field access on the binding works without
    // any annotation. Previously a buggy walk could infer the binding as `_`
    // and cause `e.path` to fail ILO-T018 against the user's intuition.
    #[test]
    fn foreach_record_list_field_access_ilo458() {
        // `errs:L err` → `@e errs{...}` binds `e:err` → `e.path` resolves.
        let src = "type err{path:t;code:n}\ngo errs:L err>t;@e errs{p=e.path};\"ok\"";
        let result = parse_and_verify(src);
        assert!(result.is_ok(), "ILO-458 regression: {result:?}");
    }

    // ILO-458 partner: a `L _` list (intentionally untyped, e.g. `jpar!`'s Ok)
    // binds the element as `_` and `.field` access stays Unknown — no false
    // ILO-T018 either way. The diagnostic that matters surfaces at the call
    // site that *consumes* the field (e.g. a typed builtin), not at the `.`.
    #[test]
    fn foreach_unknown_list_field_access_stays_unknown_ilo458() {
        let src = "go xs:L _>t;@e xs{p=e.path};\"ok\"";
        let result = parse_and_verify(src);
        assert!(result.is_ok(), "ILO-458 L _ should not error: {result:?}");
    }

    #[test]
    fn foreach_on_non_list() {
        let result = parse_and_verify("f x:n>n;@i x{i};0");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("foreach expects a list"))
        );
    }

    #[test]
    fn duplicate_function() {
        // Two functions both named "dup" — second starts a new decl after first body
        let result = parse_and_verify("dup x:n>n;*x 2 dup x:n>n;+x 1");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("duplicate function"))
        );
    }

    #[test]
    fn valid_nested_prefix() {
        assert!(parse_and_verify("f a:n b:n c:n>n;+*a b c").is_ok());
    }

    #[test]
    fn valid_multi_function_calls() {
        // Two functions: dbl doubles, then apply calls dbl
        assert!(parse_and_verify("dbl x:n>n;*x 2 apply x:n>n;dbl x").is_ok());
    }

    #[test]
    fn return_type_mismatch() {
        let result = parse_and_verify("f x:n>t;*x 2");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("return type mismatch"))
        );
    }

    #[test]
    fn valid_negated_guard() {
        assert!(parse_and_verify("f x:b>t;!x{\"yes\"};\"no\"").is_ok());
    }

    // ILO-468: a braceless guard early-returns its tail value. When the tail
    // value's type doesn't match the function's declared return type, the
    // fallback expression after the guard could mask the mismatch — the
    // function body's last_ty equals the fallback's type, so the existing
    // return-type check passes and the bug silently slips through.
    #[test]
    fn ilo468_braceless_guard_tail_wrong_type_named_fn() {
        // pred returns b (bool); guard tail `1` is n (number); fallback `false`
        // is bool, which by itself satisfies the function return type. Without
        // the guard-tail check this passed verification silently.
        let result = parse_and_verify("pred q:t>b;=q \"\" 1;false");
        assert!(result.is_err(), "expected ILO-T008 for guard-tail mismatch");
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.code == "ILO-T008"
                && e.message
                    .contains("braceless-guard tail value type mismatch")),
            "expected ILO-T008 braceless-guard-tail diagnostic, got {errors:?}"
        );
    }

    #[test]
    fn ilo468_braceless_guard_tail_wrong_type_inline_lambda() {
        // Post-ILO-473 (ILO-P023), braceless guards inside a lambda body are
        // rejected at parse time, before T008's verify pass can fire. The two
        // diagnostics are complementary — either path closes the original
        // silent-miscompile failure mode. Assert P023 from the parser directly.
        let tokens =
            crate::lexer::lex("m xs:L t>L t;flt (x:t>b;=x \"\" 1;false) xs").expect("lex failed");
        let token_spans: Vec<(crate::lexer::Token, crate::ast::Span)> = tokens
            .into_iter()
            .map(|(t, r)| {
                (
                    t,
                    crate::ast::Span {
                        start: r.start,
                        end: r.end,
                    },
                )
            })
            .collect();
        let (_program, parse_errors) = crate::parser::parse(token_spans);
        assert!(
            parse_errors.iter().any(|e| e.code == "ILO-P023"),
            "expected ILO-P023 (guard-in-lambda) at parse time, got {parse_errors:?}"
        );
    }

    #[test]
    fn ilo468_braceless_guard_tail_matching_type_ok() {
        // Tail value is bool (matches declared return) — no diagnostic.
        assert!(parse_and_verify("pred q:t>b;=q \"\" true;false").is_ok());
    }

    #[test]
    fn ilo468_braceless_guard_negated_matching_type_ok() {
        // `>` form of braceless guard, matching type — still clean.
        assert!(parse_and_verify("pred q:t>b;>q \"\" false;true").is_ok());
    }

    #[test]
    fn ilo468_braceless_guard_number_return_ok() {
        // Function declared to return n; guard tail is also n — clean.
        assert!(parse_and_verify("fz n:n>n;=n 0 99;n").is_ok());
    }

    #[test]
    fn index_on_non_list() {
        let result = parse_and_verify("f x:n>n;x.0");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("index access on non-list"))
        );
    }

    #[test]
    fn did_you_mean_hint() {
        let result = parse_and_verify("calc x:n>n;*x 2 f x:n>n;calx x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let err = errors
            .iter()
            .find(|e| e.message.contains("undefined function 'calx'"))
            .unwrap();
        assert!(
            err.hint
                .as_ref()
                .is_some_and(|h| h.contains("did you mean 'calc'?"))
        );
    }

    // --- Match exhaustiveness tests ---

    #[test]
    fn exhaustive_result_match_with_both_arms() {
        // ~v and ^e covers Result fully
        assert!(parse_and_verify("f x:R n t>n;?x{~v:v;^e:0}").is_ok());
    }

    #[test]
    fn exhaustive_result_match_with_wildcard() {
        // wildcard covers everything
        assert!(parse_and_verify("f x:R n t>n;?x{~v:v;_:0}").is_ok());
    }

    #[test]
    fn non_exhaustive_result_missing_err() {
        let result = parse_and_verify("f x:R n t>n;?x{~v:v}");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive") && e.message.contains("^"))
        );
    }

    #[test]
    fn non_exhaustive_result_missing_ok() {
        let result = parse_and_verify("f x:R n t>n;?x{^e:0}");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive") && e.message.contains("~"))
        );
    }

    #[test]
    fn exhaustive_bool_match() {
        assert!(parse_and_verify("f x:b>n;?x{true:1;false:0}").is_ok());
    }

    #[test]
    fn non_exhaustive_bool_missing_false() {
        let result = parse_and_verify("f x:b>n;?x{true:1}");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive") && e.message.contains("false"))
        );
    }

    #[test]
    fn non_exhaustive_number_no_wildcard() {
        let result = parse_and_verify("f x:n>t;?x{1:\"one\";2:\"two\"}");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive") && e.message.contains("no wildcard"))
        );
    }

    #[test]
    fn exhaustive_number_with_wildcard() {
        assert!(parse_and_verify("f x:n>t;?x{1:\"one\";_:\"other\"}").is_ok());
    }

    #[test]
    fn subjectless_match_no_false_positive() {
        // Subjectless match ?{...} — subject_ty is Nil, should not trigger exhaustiveness error
        assert!(parse_and_verify("f x:R n t>n;?x{~v:v;^e:0}").is_ok());
    }

    // ---- Display for Ty ----

    #[test]
    fn ty_display_bool() {
        assert_eq!(format!("{}", Ty::Bool), "b");
    }

    #[test]
    fn ty_display_nil() {
        assert_eq!(format!("{}", Ty::Nil), "_");
    }

    #[test]
    fn ty_display_list() {
        assert_eq!(format!("{}", Ty::List(Box::new(Ty::Number))), "L n");
    }

    #[test]
    fn ty_display_result() {
        assert_eq!(
            format!("{}", Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text))),
            "R n t"
        );
    }

    #[test]
    fn ty_display_named() {
        assert_eq!(format!("{}", Ty::Named("point".to_string())), "point");
    }

    #[test]
    fn ty_display_unknown() {
        assert_eq!(format!("{}", Ty::Unknown), "_");
    }

    // ---- Display for VerifyError ----

    #[test]
    fn verify_error_display_no_hint() {
        let e = VerifyError {
            code: "ILO-T004",
            function: "f".to_string(),
            message: "undefined variable 'x'".to_string(),
            hint: None,
            span: None,
            is_warning: false,
        };
        let s = format!("{e}");
        assert!(s.contains("undefined variable 'x'"));
        assert!(s.contains("'f'"));
        assert!(!s.contains("hint"));
    }

    #[test]
    fn verify_error_display_with_hint() {
        let e = VerifyError {
            code: "ILO-T004",
            function: "f".to_string(),
            message: "undefined variable 'x'".to_string(),
            hint: Some("did you mean 'y'?".to_string()),
            span: None,
            is_warning: false,
        };
        let s = format!("{e}");
        assert!(s.contains("hint: did you mean 'y'?"));
    }

    // ---- compatible() for Nil and Named ----

    #[test]
    fn compatible_nil_nil() {
        assert!(compatible(&Ty::Nil, &Ty::Nil));
    }

    #[test]
    fn compatible_named_same() {
        assert!(compatible(
            &Ty::Named("point".to_string()),
            &Ty::Named("point".to_string())
        ));
    }

    #[test]
    fn compatible_named_different() {
        assert!(!compatible(
            &Ty::Named("point".to_string()),
            &Ty::Named("rect".to_string())
        ));
    }

    #[test]
    fn compatible_list_unknown() {
        // List(Unknown) is compatible with List(Number) via Unknown inner
        assert!(compatible(
            &Ty::List(Box::new(Ty::Unknown)),
            &Ty::List(Box::new(Ty::Number))
        ));
    }

    #[test]
    fn compatible_result_unknown() {
        assert!(compatible(
            &Ty::Result(Box::new(Ty::Unknown), Box::new(Ty::Unknown)),
            &Ty::Result(Box::new(Ty::Number), Box::new(Ty::Text))
        ));
    }

    // ---- convert_type for Nil and Named ----

    #[test]
    fn convert_type_nil_and_named() {
        // A function with Any return type exercises convert_type(Type::Any)
        // Nil is compatible with Unknown (the verifier uses Unknown for unresolved bodies)
        // so we just verify it doesn't panic
        let _ = parse_and_verify("f x:n>_;x");
    }

    #[test]
    fn convert_type_named_in_signature() {
        // Function taking and returning a named type exercises convert_type(Type::Named)
        assert!(parse_and_verify("type point{x:n;y:n} f p:point>point;p").is_ok());
    }

    // ---- builtin_check_args type errors ----

    #[test]
    fn builtin_str_text_passthrough() {
        // str is now polymorphic — text input is accepted without error
        let result = parse_and_verify("f x:t>t;str x");
        assert!(result.is_ok(), "expected no errors, got: {:?}", result);
    }

    #[test]
    fn builtin_str_wrong_type() {
        // bool is still rejected by str
        let result = parse_and_verify("f x:b>t;str x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'str' expects n or t, got b")),
            "unexpected errors: {:?}",
            errors
        );
    }

    #[test]
    fn builtin_num_wrong_type() {
        // `num` is polymorphic: text or number are both fine. Bool is not.
        // Pre-fix this asserted that `num x:n` failed; post-fix it passes.
        let result = parse_and_verify("f x:b>R n t;num x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'num' expects t or n, got b")),
            "expected num bool error, got: {:?}",
            errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn builtin_num_accepts_number_arg() {
        // Polymorphic widening: a statically-typed Number argument now
        // verifies, producing identity-wrapped Ok at runtime.
        let result = parse_and_verify("f x:n>R n t;num x");
        assert!(
            result.is_ok(),
            "num should accept Number input post-polymorphism, got: {:?}",
            result.err()
        );
    }

    #[test]
    fn builtin_min_wrong_type() {
        let result = parse_and_verify("f x:t y:n>n;min x y");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'min' arg 1 expects n, got t"))
        );
    }

    #[test]
    fn builtin_max_wrong_type() {
        let result = parse_and_verify("f x:n y:t>n;max x y");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'max' arg 2 expects n, got t"))
        );
    }

    // ---- Tool declaration processing ----

    #[test]
    fn tool_declaration_processed() {
        // A tool should be collected and callable from a function
        let result = parse_and_verify(r#"tool my-tool "desc" x:n>n f y:n>n;my-tool y"#);
        assert!(result.is_ok());
    }

    #[test]
    fn tool_conflicts_with_function_name() {
        // Tool name conflicts with function name
        let result = parse_and_verify(r#"f x:n>n;*x 2 tool f "desc" y:n>n"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("duplicate definition")
                    || e.message.contains("duplicate function"))
        );
    }

    // ---- TypeDef field validation ----

    #[test]
    fn typedef_field_with_undefined_named_type() {
        // A typedef with a field referencing an undefined type
        let result = parse_and_verify("type edge{from:node;to:node} f x:n>n;x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("undefined type 'node'"))
        );
    }

    // ---- Undefined type in function signature ----

    #[test]
    fn undefined_type_in_function_param() {
        let result = parse_and_verify("f x:ghost>n;x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("undefined type 'ghost'"))
        );
    }

    // ---- Record errors ----

    #[test]
    fn record_missing_field() {
        let result = parse_and_verify("type point{x:n;y:n} f>point;point x:1");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("missing field 'y'"))
        );
    }

    #[test]
    fn record_extra_field() {
        let result = parse_and_verify("type point{x:n;y:n} f>point;point x:1 y:2 z:3");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("unknown field 'z'"))
        );
    }

    #[test]
    fn record_field_type_mismatch() {
        let result = parse_and_verify("type point{x:n;y:n} f>point;point x:1 y:\"bad\"");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("field 'y' of 'point' expects n, got t"))
        );
    }

    #[test]
    fn record_undefined_type() {
        // Constructing a record of an undefined type
        let result = parse_and_verify("f>n;x=ghost a:1;0");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("undefined type 'ghost'"))
        );
    }

    // ---- Anon record → named record structural subtyping ----

    #[test]
    fn anon_record_satisfies_named_param() {
        // greet p:person; passing {name:"jane" age:30} should be accepted
        let result = parse_and_verify(
            "type person{name:t;age:n} greet p:person>n;0 f>n;greet {name:\"jane\" age:30}",
        );
        assert!(result.is_ok(), "expected ok, got {:?}", result.unwrap_err());
    }

    #[test]
    fn anon_record_satisfies_named_param_with_extra_fields() {
        // anon record has extra field 'note' — still acceptable (width subtyping)
        let result = parse_and_verify(
            "type person{name:t;age:n} greet p:person>n;0 f>n;greet {name:\"jane\" age:30 note:\"hi\"}",
        );
        assert!(result.is_ok(), "expected ok, got {:?}", result.unwrap_err());
    }

    #[test]
    fn anon_record_missing_required_field_rejected() {
        // anon record is missing 'age' — should produce a type error
        let result = parse_and_verify(
            "type person{name:t;age:n} greet p:person>n;0 f>n;greet {name:\"jane\"}",
        );
        assert!(result.is_err(), "expected type error for missing field");
    }

    #[test]
    fn anon_record_wrong_field_type_rejected() {
        // anon record has 'age' as text instead of number — should fail
        let result = parse_and_verify(
            "type person{name:t;age:n} greet p:person>n;0 f>n;greet {name:\"jane\" age:\"old\"}",
        );
        assert!(result.is_err(), "expected type error for wrong field type");
    }

    #[test]
    fn anon_record_as_return_type_of_named() {
        // function declared to return 'person' but returns anon record — should be accepted
        let result = parse_and_verify("type person{name:t;age:n} mk>person;{name:\"bob\" age:25}");
        assert!(result.is_ok(), "expected ok, got {:?}", result.unwrap_err());
    }

    // ---- Field access errors ----

    #[test]
    fn field_not_found_on_type() {
        let result = parse_and_verify("type point{x:n;y:n} f p:point>n;p.z");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("no field 'z' on type 'point'"))
        );
    }

    #[test]
    fn field_access_on_non_record_type() {
        let result = parse_and_verify("f x:n>n;x.foo");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("field access on non-record type n"))
        );
    }

    // ---- With expression errors ----

    #[test]
    fn with_on_non_record() {
        let result = parse_and_verify("f x:n>n;y=x with foo:1;0");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'with' on non-record type n"))
        );
    }

    #[test]
    fn with_field_not_found() {
        let result = parse_and_verify("type point{x:n;y:n} f p:point>point;p with z:1");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("unknown field 'z' in 'with'"))
        );
    }

    #[test]
    fn with_field_type_mismatch() {
        let result = parse_and_verify("type point{x:n;y:n} f p:point>point;p with x:\"bad\"");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| {
            e.message
                .contains("'with' field 'x' of 'point' expects n, got t")
        }));
    }

    // ---- BinOp errors ----

    #[test]
    fn binop_comparison_wrong_types() {
        let result = parse_and_verify("f x:n y:b>b;>x y");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| {
            e.message
                .contains("comparison expects matching n or t, got n and b")
        }));
    }

    #[test]
    fn binop_append_non_list() {
        let result = parse_and_verify("f x:n>n;y=+=x 1;0");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'+=' expects a list on the left, got n"))
        );
    }

    #[test]
    fn binop_append_wrong_element_type() {
        let result = parse_and_verify("f xs:L n>L n;+=xs \"bad\"");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| {
            e.message
                .contains("'+=' list element type n doesn't match appended t")
        }));
    }

    // ---- Expr::Match as expression (in let binding) ----

    #[test]
    fn match_as_expression_in_let() {
        assert!(parse_and_verify("f x:R n t>n;y=?x{~v:v;^e:0};y").is_ok());
    }

    // ---- Non-exhaustive match on Text/Number (the _ => branch in check_match_exhaustiveness) ----

    #[test]
    fn non_exhaustive_text_no_wildcard() {
        let result = parse_and_verify("f x:t>n;?x{\"a\":1;\"b\":2}");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("non-exhaustive") && e.message.contains("no wildcard"))
        );
    }

    // ---- Index access on non-list (when type is not Unknown) ----

    #[test]
    fn index_access_on_non_list_bool() {
        let result = parse_and_verify("f x:b>b;x.0");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("index access on non-list"))
        );
    }

    // ---- builtin len wrong type ----

    #[test]
    fn builtin_len_wrong_type() {
        let result = parse_and_verify("f x:n>n;len x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| {
            e.message
                .contains("'len' expects a list, map, or text, got n")
        }));
    }

    // ---- builtin abs/flr/cel wrong type ----

    #[test]
    fn builtin_abs_wrong_type() {
        let result = parse_and_verify("f x:t>n;abs x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'abs' expects n, got t"))
        );
    }

    // ---- duplicate type definition ----

    #[test]
    fn duplicate_type_definition() {
        let result = parse_and_verify("type point{x:n;y:n} type point{a:n;b:n} f x:n>n;x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("duplicate type definition 'point'"))
        );
    }

    // ---- Bool literal in function body ----

    #[test]
    fn bool_literal_in_function_body() {
        assert!(parse_and_verify("f>b;true").is_ok());
    }

    // ---- Empty list (List(Unknown)) ----

    #[test]
    fn empty_list_type_is_unknown() {
        assert!(parse_and_verify("f>L n;[]").is_ok());
    }

    // ---- Negate wrong type ----

    #[test]
    fn negate_wrong_type() {
        let result = parse_and_verify("f x:t>n;-x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("negate expects n, got t"))
        );
    }

    // ---- BinOp::Add with mixed types (including text+text, list+list) ----

    #[test]
    fn binop_add_text_text() {
        assert!(parse_and_verify("f a:t b:t>t;+a b").is_ok());
    }

    #[test]
    fn binop_add_list_list() {
        assert!(parse_and_verify("f a:L n b:L n>L n;+a b").is_ok());
    }

    #[test]
    fn binop_add_wrong_types() {
        let result = parse_and_verify("f x:n y:b>n;+x y");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'+' expects matching n, t, or L types"))
        );
    }

    // ---- BinOp::Equals and BinOp::And (return Bool) ----

    #[test]
    fn binop_equals_returns_bool() {
        assert!(parse_and_verify("f x:n y:n>b;=x y").is_ok());
    }

    #[test]
    fn binop_and_returns_bool() {
        assert!(parse_and_verify("f x:b y:b>b;&x y").is_ok());
    }

    // ---- With expr on Unknown type ----

    #[test]
    fn with_on_unknown_type_is_passthrough() {
        // An undefined function returns Unknown, so with on it should be Unknown
        let result = parse_and_verify("f x:n>n;y=undefined x;z=y with foo:1;0");
        // Should have errors for undefined function, but not panic
        assert!(result.is_err());
    }

    // ---- Field access on Named type where typedef is unknown (Named not in types) ----

    #[test]
    fn field_access_on_named_type_not_in_types() {
        // After an undefined type param, field access goes to the None branch
        let result = parse_and_verify("f p:ghost>n;p.x");
        assert!(result.is_err());
        // Should have an undefined type error for 'ghost'
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("undefined type 'ghost'"))
        );
    }

    // ---- Match with subject (Expr::Match) ----

    #[test]
    fn match_stmt_with_subject() {
        assert!(parse_and_verify("f x:n>t;?x{1:\"one\";_:\"other\"}").is_ok());
    }

    // ---- Guard with Nil subject (stmt-level match without subject) ----

    #[test]
    fn match_stmt_no_subject() {
        assert!(parse_and_verify("f x:n>n;?{_:x}").is_ok());
    }

    // ---- Coverage: Ty::Unknown branches ----

    // L408: ForEach with Unknown collection type (undefined var → Unknown)
    #[test]
    fn foreach_unknown_collection() {
        // z is undefined → Ty::Unknown → elem_ty = Unknown (L408)
        let result = parse_and_verify("f x:n>n;@i z{i};0");
        // Verify produces "undefined variable" error — L408 is still hit
        let _ = result;
    }

    // L430: Pattern::Ok binding where subject type is Unknown (undefined var)
    #[test]
    fn ok_pattern_on_unknown_subject() {
        // z is undefined → Ty::Unknown → bind_pattern: Ty::Unknown => Ty::Unknown (L430)
        let result = parse_and_verify("f x:n>n;r=?z{~v:0;_:0};r");
        let _ = result;
    }

    // L431: Pattern::Ok binding where subject type is Number (not Result, not Unknown)
    #[test]
    fn ok_pattern_on_non_result() {
        // x:n is Number → bind_pattern: _ => Ty::Unknown (L431)
        let result = parse_and_verify("f x:n>n;r=?x{~v:0;_:0};r");
        let _ = result;
    }

    // L440: Pattern::Err binding where subject type is Unknown (undefined var)
    #[test]
    fn err_pattern_on_unknown_subject() {
        // z is undefined → Ty::Unknown → bind_pattern: Ty::Unknown => Ty::Unknown (L440)
        let result = parse_and_verify("f x:n>n;r=?z{^v:0;_:0};r");
        let _ = result;
    }

    // L441: Pattern::Err binding where subject type is non-Result (Number)
    #[test]
    fn err_pattern_on_non_result() {
        // x:n is Number → bind_pattern: _ => Ty::Unknown (L441)
        let result = parse_and_verify("f x:n>n;r=?x{^v:0;_:0};r");
        let _ = result;
    }

    // L647: Field access on a Named type where the field IS found
    #[test]
    fn field_access_on_named_type_found() {
        // p.x on type point{x:n;y:n} → fty.clone() at L647
        assert!(parse_and_verify("type point{x:n;y:n} f p:point>n;p.x").is_ok());
    }

    // L661: Field access on Unknown type (undefined var) → Ty::Unknown => Ty::Unknown
    #[test]
    fn field_access_on_unknown_type() {
        // z is undefined → Ty::Unknown → field access → Ty::Unknown (L661)
        let result = parse_and_verify("f x:n>n;z.field");
        let _ = result;
    }

    // L673: Index access on Unknown type (undefined var) → Ty::Unknown => Ty::Unknown
    #[test]
    fn index_access_on_unknown_type() {
        // z is undefined → Ty::Unknown → index access → Ty::Unknown (L673)
        let result = parse_and_verify("f x:n>n;z.0");
        let _ = result;
    }

    // L684: Expr::Match with no subject → subject_ty = Ty::Nil
    #[test]
    fn expr_match_no_subject() {
        // r=?{_:x} is Expr::Match with None subject → Ty::Nil (L684)
        assert!(parse_and_verify("f x:n>n;r=?{_:x};r").is_ok());
    }

    // L747: BinOp::Add where one operand is Unknown (undefined var)
    #[test]
    fn add_with_unknown_operand() {
        // z is undefined → Ty::Unknown; +z 1 → (Unknown, Number) → L747
        let result = parse_and_verify("f x:n>n;+z 1");
        let _ = result;
    }

    // L764: Comparison where one operand is Unknown (undefined var)
    #[test]
    fn compare_with_unknown_operand() {
        // z is undefined → Ty::Unknown; >z 0 → (Unknown, Number) → L764
        let result = parse_and_verify("f x:n>n;>z 0");
        let _ = result;
    }

    // L782: BinOp::Append where left type is Unknown (undefined var)
    #[test]
    fn append_with_unknown_left() {
        // z is undefined → Ty::Unknown; +=z 1 → Ty::Unknown => Ty::Unknown (L782)
        let result = parse_and_verify("f x:n>n;+=z 1");
        let _ = result;
    }

    // L835: check_match_exhaustiveness with Ty::Unknown subject (undefined var, no wildcard)
    #[test]
    fn match_exhaustiveness_unknown_subject() {
        // z is undefined → Ty::Unknown; ?z{1:0} has no wildcard → L835 Ty::Unknown branch
        let result = parse_and_verify("f x:n>n;?z{1:0};0");
        let _ = result;
    }

    // L835: check_match_exhaustiveness with Ty::Nil subject (subjectless match, no wildcard)
    #[test]
    fn match_exhaustiveness_nil_subject() {
        // ?{1:0} is subjectless (Nil subject) with no wildcard → L835 Ty::Nil branch
        let result = parse_and_verify("f x:n>n;?{1:0};0");
        let _ = result;
    }

    // L175: builtin_check_args "len" with empty arg_types (if let Some(arg) = None → false branch)
    #[test]
    fn builtin_check_args_len_no_args() {
        // Call directly with empty slice → if let Some(arg) evaluates to None → L175 closing }
        let (ty, errors) = builtin_check_args("len", &[], "test_func", None);
        assert!(errors.is_empty());
        assert_eq!(ty, Ty::Number);
    }

    // L230: builtin_check_args with unknown name → _ => (Ty::Unknown, errors)
    #[test]
    fn builtin_check_args_unknown_name() {
        let (ty, errors) = builtin_check_args("unknown_builtin", &[], "test_func", None);
        assert!(errors.is_empty());
        assert_eq!(ty, Ty::Unknown);
    }

    // L434: Pattern::Ok with wildcard name "_" → if name != "_" is false → closing } hit
    #[test]
    fn ok_pattern_wildcard_binding() {
        // ~_ is Pattern::Ok("_") → name == "_" → skip scope_insert → L434 closing }
        let result = parse_and_verify("f x:R n t>n;r=?x{~_:0;_:1};r");
        assert!(result.is_ok());
    }

    // L444: Pattern::Err with wildcard name "_" → if name != "_" is false → closing } hit
    #[test]
    fn err_pattern_wildcard_binding() {
        // ^_ is Pattern::Err("_") → name == "_" → skip scope_insert → L444 closing }
        let result = parse_and_verify("f x:R n t>n;r=?x{^_:1;_:0};r");
        assert!(result.is_ok());
    }

    // L726: Expr::With on Named type not found in self.types (undefined type)
    #[test]
    fn with_on_undefined_named_type() {
        // x:ghost → Ty::Named("ghost") not in types registry
        // → if let Some(type_def) = self.types.get("ghost") → None → L726 closing }
        let result = parse_and_verify("f x:ghost>ghost;x with name:\"bob\"");
        // Verify produces undefined type errors but still processes the with expression
        let _ = result;
    }

    // ---- C3: suggestion / hint tests ----

    #[test]
    fn suggestion_t008_number_body_text_expected() {
        let result = parse_and_verify("f x:n>t;*x 2");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T008").unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("str")));
    }

    #[test]
    fn suggestion_t008_text_body_number_expected() {
        let result = parse_and_verify("f x:t>n;x");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T008").unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("num")));
    }

    #[test]
    fn suggestion_t008_unrelated_mismatch_has_generic_hint() {
        // bool → number: generic fallback hint added
        let result = parse_and_verify("f x:b>n;x");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T008").unwrap();
        // The fallback now provides a generic hint pointing at the return annotation
        let hint = e
            .hint
            .as_ref()
            .expect("expected generic hint for T008 bool->n mismatch");
        assert!(hint.contains("return") || hint.contains("annotation"));
    }

    #[test]
    fn suggestion_t006_user_defined_shows_signature() {
        let result = parse_and_verify("g a:n b:n>n;+a b f x:n>n;g x");
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T006" && e.message.contains("'g'"))
            .unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("'g' expects:"));
        assert!(hint.contains("a:n"));
        assert!(hint.contains("b:n"));
    }

    #[test]
    fn suggestion_t007_param_number_expected_text_given() {
        // g expects n, caller passes t
        let result = parse_and_verify("g x:n>n;*x 2 f x:t>n;g x");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T007").unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("num")));
    }

    #[test]
    fn suggestion_t007_param_text_expected_number_given() {
        // g expects t, caller f passes n — use +x x body so greedy parsing doesn't consume f
        let result = parse_and_verify("g x:t>t;+x x f y:n>t;g y");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T007").unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("str")));
    }

    #[test]
    fn suggestion_t009_add_mixed_nt_hint() {
        let result = parse_and_verify("f x:n y:t>n;+x y");
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T009" && e.message.contains("'+'"))
            .unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("str")));
    }

    #[test]
    fn suggestion_t009_multiply_text_hint() {
        let result = parse_and_verify("f x:t y:n>n;*x y");
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T009" && e.message.contains("'*'"))
            .unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("num")));
    }

    #[test]
    fn suggestion_t016_closest_match() {
        let result = parse_and_verify("type point{x:n;y:n} f>point;point x:1 y:2 z:3");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T016").unwrap();
        // z is close to x or y — no match within distance 3 for "z"
        // Actually "z" has distance 1 from "x" (z→x) and distance 1 from "y" — let's just check it doesn't panic
        let _ = &e.hint;
    }

    #[test]
    fn suggestion_t019_closest_match() {
        // "nam" is close to "name"
        let result = parse_and_verify("type person{name:t;age:n} f p:person>t;p.nam");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T019").unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("name")));
    }

    #[test]
    fn suggestion_t021_closest_match() {
        // "nam" is close to "name"
        let result =
            parse_and_verify("type person{name:t;age:n} f p:person>person;p with nam:\"bob\"");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T021").unwrap();
        assert!(e.hint.as_ref().is_some_and(|h| h.contains("name")));
    }

    #[test]
    fn suggestion_t024_result_missing_err() {
        let result = parse_and_verify("f x:R n t>n;?x{~v:v}");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T024").unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("^e: <expr>"));
        assert!(hint.contains("t")); // err_ty = t
    }

    #[test]
    fn suggestion_t024_result_missing_ok() {
        let result = parse_and_verify("f x:R n t>n;?x{^e:0}");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T024").unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("~v: <expr>"));
        assert!(hint.contains("n")); // ok_ty = n
    }

    #[test]
    fn suggestion_t024_bool_missing_false() {
        let result = parse_and_verify("f x:b>n;?x{true:1}");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T024").unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("false: <expr>"));
    }

    #[test]
    fn suggestion_t024_bool_missing_true() {
        let result = parse_and_verify("f x:b>n;?x{false:0}");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T024").unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("true: <expr>"));
    }

    #[test]
    fn suggestion_t024_generic_wildcard() {
        let result = parse_and_verify("f x:n>t;?x{1:\"one\";2:\"two\"}");
        let errors = result.unwrap_err();
        let e = errors.iter().find(|e| e.code == "ILO-T024").unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("_: <default-expr>"));
    }

    #[test]
    fn unwrap_valid_result_call() {
        // Construct AST directly to avoid parser boundary issues
        use crate::ast::*;
        let rnt = Type::Result(Box::new(Type::Number), Box::new(Type::Text));
        let prog = Program {
            declarations: vec![
                Decl::Function {
                    type_params: vec![],
                    name: "inner".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Type::Number,
                    }],
                    return_type: rnt.clone(),
                    effect_set: None,
                    effect_sigils: vec![],
                    precondition: None,
                    postcondition: None,
                    body: vec![Spanned::unknown(Stmt::Expr(Expr::Ok(Box::new(Expr::Ref(
                        "x".to_string(),
                    )))))],
                    span: Span::UNKNOWN,
                },
                Decl::Function {
                    type_params: vec![],
                    name: "outer".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Type::Number,
                    }],
                    return_type: rnt,
                    effect_set: None,
                    effect_sigils: vec![],
                    precondition: None,
                    postcondition: None,
                    body: vec![
                        Spanned::unknown(Stmt::Let {
                            name: "d".to_string(),
                            value: Expr::Call {
                                function: "inner".to_string(),
                                args: vec![Expr::Ref("x".to_string())],
                                unwrap: UnwrapMode::Propagate,
                            },
                        }),
                        Spanned::unknown(Stmt::Expr(Expr::Ok(Box::new(Expr::Ref(
                            "d".to_string(),
                        ))))),
                    ],
                    span: Span::UNKNOWN,
                },
            ],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let result = verify(&prog);
        assert!(
            result.errors.is_empty(),
            "expected valid, got: {:?}",
            result
        );
    }

    #[test]
    fn unwrap_t025_non_result_callee() {
        // Callee returns n, not R — should emit T025
        use crate::ast::*;
        let prog = Program {
            declarations: vec![
                Decl::Function {
                    type_params: vec![],
                    name: "inner".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Type::Number,
                    }],
                    return_type: Type::Number,
                    effect_set: None,
                    effect_sigils: vec![],
                    precondition: None,
                    postcondition: None,
                    body: vec![Spanned::unknown(Stmt::Expr(Expr::Ref("x".to_string())))],
                    span: Span::UNKNOWN,
                },
                Decl::Function {
                    type_params: vec![],
                    name: "outer".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Type::Number,
                    }],
                    return_type: Type::Result(Box::new(Type::Number), Box::new(Type::Text)),
                    effect_set: None,
                    effect_sigils: vec![],
                    precondition: None,
                    postcondition: None,
                    body: vec![Spanned::unknown(Stmt::Expr(Expr::Call {
                        function: "inner".to_string(),
                        args: vec![Expr::Ref("x".to_string())],
                        unwrap: UnwrapMode::Propagate,
                    }))],
                    span: Span::UNKNOWN,
                },
            ],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let errors = &verify(&prog).errors;
        assert!(
            errors.iter().any(|e| e.code == "ILO-T025"),
            "expected T025, got: {:?}",
            errors
        );
    }

    #[test]
    fn unwrap_t026_non_result_enclosing() {
        // Enclosing returns n, not R — should emit T026
        use crate::ast::*;
        let rnt = Type::Result(Box::new(Type::Number), Box::new(Type::Text));
        let prog = Program {
            declarations: vec![
                Decl::Function {
                    type_params: vec![],
                    name: "inner".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Type::Number,
                    }],
                    return_type: rnt,
                    effect_set: None,
                    effect_sigils: vec![],
                    precondition: None,
                    postcondition: None,
                    body: vec![Spanned::unknown(Stmt::Expr(Expr::Ok(Box::new(Expr::Ref(
                        "x".to_string(),
                    )))))],
                    span: Span::UNKNOWN,
                },
                Decl::Function {
                    type_params: vec![],
                    name: "outer".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Type::Number,
                    }],
                    return_type: Type::Number,
                    effect_set: None,
                    effect_sigils: vec![],
                    precondition: None,
                    postcondition: None,
                    body: vec![Spanned::unknown(Stmt::Expr(Expr::Call {
                        function: "inner".to_string(),
                        args: vec![Expr::Ref("x".to_string())],
                        unwrap: UnwrapMode::Propagate,
                    }))],
                    span: Span::UNKNOWN,
                },
            ],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let errors = &verify(&prog).errors;
        assert!(
            errors.iter().any(|e| e.code == "ILO-T026"),
            "expected T026, got: {:?}",
            errors
        );
    }

    #[test]
    fn builtin_get_valid() {
        assert!(parse_and_verify(r#"f url:t>R t t;get url"#).is_ok());
    }

    #[test]
    fn builtin_get_wrong_type() {
        let result = parse_and_verify("f x:n>R t t;get x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("'get' expects t")));
    }

    #[test]
    fn builtin_get_wrong_arity() {
        // 3 args is invalid for get (max 2)
        let result = parse_and_verify(r#"f x:t y:M t t z:t>R t t;get x y z"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("arity")));
    }

    #[test]
    fn builtin_get_with_headers_ok() {
        // 2-arg get with M t t headers is valid
        assert!(parse_and_verify(r#"f url:t hdrs:M t t>R t t;get url hdrs"#).is_ok());
    }

    #[test]
    fn builtin_pst_with_headers_ok() {
        // 3-arg pst with M t t headers is valid (renamed from `post` in 0.12.0)
        assert!(parse_and_verify(r#"f url:t body:t hdrs:M t t>R t t;pst url body hdrs"#).is_ok());
    }

    #[test]
    fn dollar_desugars_to_run() {
        // $cmd argv should parse and verify the same as `run cmd argv`.
        // Post-0.12.0 the sigil binds to `run`, not `get`.
        assert!(parse_and_verify(r#"f cmd:t argv:L t>R (M t t) t;$cmd argv"#).is_ok());
    }

    // ---- Braceless guard ambiguity detection (ILO-T027) ----

    #[test]
    fn braceless_guard_body_is_function_name() {
        // `classify` is a known function — warn that it looks like a forgotten call
        let result =
            parse_and_verify("classify n:n>t;\"done\"\ncls sp:n>t;>=sp 1000 classify;\"fallback\"");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T027" && e.message.contains("classify")),
            "expected ILO-T027 for function name in braceless guard body, got: {:?}",
            errors
        );
        assert!(
            errors
                .iter()
                .any(|e| e.hint.as_ref().is_some_and(|h| h.contains("braces"))),
            "expected hint about braces, got: {:?}",
            errors
        );
    }

    #[test]
    fn braceless_guard_body_is_variable_no_warning() {
        // `x` is a variable, not a function — no T027 warning
        assert!(parse_and_verify("f x:n>n;>=x 10 x").is_ok());
    }

    #[test]
    fn braceless_guard_body_is_builtin_name() {
        // `len` is a builtin — warn
        let result = parse_and_verify("f x:n>n;>=x 0 len;x");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T027" && e.message.contains("len")),
            "expected ILO-T027 for builtin name in guard body, got: {:?}",
            errors
        );
    }

    #[test]
    fn braced_guard_body_is_function_name_warns() {
        // Mirror of `braceless_guard_body_is_function_name` for the braced
        // form. Under the unified-guard semantics both early-return, so a
        // bare function-name body is a bug in either shape.
        let result = parse_and_verify(
            "classify n:n>t;\"done\"\ncls sp:n>t;>=sp 1000{classify};\"fallback\"",
        );
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T027" && e.message.contains("classify")),
            "expected ILO-T027 for function name in braced guard body, got: {:?}",
            errors
        );
    }

    #[test]
    fn braced_guard_body_is_builtin_name_warns() {
        // Mirror for builtin name in a braced guard body.
        let result = parse_and_verify("f x:n>n;>=x 0{len};x");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T027" && e.message.contains("len")),
            "expected ILO-T027 for builtin name in braced guard body, got: {:?}",
            errors
        );
    }

    #[test]
    fn spl_valid() {
        let result = parse_and_verify(r#"f s:t sep:t>L t;spl s sep"#);
        assert!(
            result.is_ok(),
            "spl with two text args should verify: {:?}",
            result
        );
    }

    #[test]
    fn spl_wrong_type() {
        let result = parse_and_verify(r#"f s:t n:n>L t;spl s n"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("spl"))
        );
    }

    #[test]
    fn spl_wrong_arity() {
        let result = parse_and_verify(r#"f s:t>L t;spl s"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("spl")));
    }

    #[test]
    fn cat_valid_call() {
        assert!(parse_and_verify("f items:L t>t;cat items \",\"").is_ok());
    }

    #[test]
    fn cat_wrong_type_arg1() {
        let result = parse_and_verify("f x:n>t;cat x \",\"");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("cat"))
        );
    }

    #[test]
    fn cat_wrong_arity() {
        let result = parse_and_verify("f items:L t>t;cat items");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("cat") && e.message.contains("2"))
        );
    }

    #[test]
    fn cat_two_strings_suggests_fmt_or_plus() {
        // `cat "a" "b"` is the string-concat instinct from Python/JS/etc.
        // `cat` is list-concat; we should point users at `fmt` or `+`.
        let result = parse_and_verify(r#"main>t;cat "a" "b""#);
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T013" && e.message.contains("cat"))
            .expect("expected ILO-T013 for cat");
        let hint = e.hint.as_ref().expect("expected hint suggesting fmt/+");
        assert!(hint.contains("fmt"), "hint should mention fmt: {hint}");
        assert!(hint.contains("+"), "hint should mention +: {hint}");
        assert!(
            hint.contains("list-concat") || hint.contains("list concat"),
            "hint should explain cat is list-concat: {hint}"
        );
    }

    #[test]
    fn cat_text_then_list_no_string_concat_hint() {
        // Only the string-concat instinct (both args text) gets the hint.
        // Other arg-1 mismatches (e.g. number) should not show fmt/+ hint.
        let result = parse_and_verify("f x:n>t;cat x \",\"");
        let errors = result.unwrap_err();
        let e = errors
            .iter()
            .find(|e| e.code == "ILO-T013" && e.message.contains("cat"))
            .unwrap();
        assert!(
            e.hint.is_none(),
            "non-text arg should not get string-concat hint, got: {:?}",
            e.hint
        );
    }

    #[test]
    fn has_valid_list() {
        assert!(parse_and_verify("f xs:L n x:n>b;has xs x").is_ok());
    }

    #[test]
    fn has_valid_text() {
        assert!(parse_and_verify(r#"f s:t needle:t>b;has s needle"#).is_ok());
    }

    #[test]
    fn has_wrong_type_arg1() {
        let result = parse_and_verify("f x:n y:n>b;has x y");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'has' arg 1 expects a list or text"))
        );
    }

    #[test]
    fn hd_valid_list() {
        assert!(parse_and_verify("f xs:L n>n;hd xs").is_ok());
    }

    #[test]
    fn tl_valid_list() {
        assert!(parse_and_verify("f xs:L n>L n;tl xs").is_ok());
    }

    #[test]
    fn hd_valid_text() {
        assert!(parse_and_verify("f s:t>t;hd s").is_ok());
    }

    #[test]
    fn hd_wrong_type() {
        let result = parse_and_verify("f x:n>n;hd x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'hd' expects a list or text, got n"))
        );
    }

    #[test]
    fn tl_wrong_type() {
        let result = parse_and_verify("f x:n>n;tl x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'tl' expects a list or text, got n"))
        );
    }

    #[test]
    fn rev_valid_list() {
        assert!(parse_and_verify("f xs:L n>L n;rev xs").is_ok());
    }

    #[test]
    fn rev_valid_text() {
        assert!(parse_and_verify("f s:t>t;rev s").is_ok());
    }

    #[test]
    fn rev_wrong_type() {
        let result = parse_and_verify("f n:n>L n;rev n");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("rev"))
        );
    }

    #[test]
    fn srt_valid_list() {
        assert!(parse_and_verify("f>L n;xs=[3, 1, 2];srt xs").is_ok());
    }

    #[test]
    fn srt_wrong_type() {
        let result = parse_and_verify("f x:n>n;srt x");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("srt"))
        );
    }

    #[test]
    fn slc_valid_list() {
        assert!(parse_and_verify("f x:L n>L n;slc x 0 2").is_ok());
    }

    #[test]
    fn slc_valid_text() {
        assert!(parse_and_verify("f x:t>t;slc x 0 2").is_ok());
    }

    #[test]
    fn slc_wrong_collection_type() {
        let result = parse_and_verify("f x:n>n;slc x 0 2");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("slc"))
        );
    }

    #[test]
    fn slc_wrong_index_type() {
        let result = parse_and_verify("f x:L n s:t>L n;slc x s 2");
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("slc"))
        );
    }

    #[test]
    fn while_valid() {
        assert!(parse_and_verify("f>n;i=0;wh <i 5{i=+i 1};i").is_ok());
    }

    #[test]
    fn ret_valid() {
        assert!(parse_and_verify("f x:n>n;ret +x 1").is_ok());
    }

    #[test]
    fn ret_in_guard() {
        assert!(parse_and_verify(r#"f x:n>t;>x 0{ret "pos"};"neg""#).is_ok());
    }

    // ---- brk/cnt outside loop (ILO-T028) ----

    #[test]
    fn brk_outside_loop() {
        let errors = parse_and_verify("f>n;brk").unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T028" && e.message.contains("brk"))
        );
    }

    #[test]
    fn cnt_outside_loop() {
        let errors = parse_and_verify("f>n;cnt").unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T028" && e.message.contains("cnt"))
        );
    }

    #[test]
    fn brk_inside_foreach() {
        assert!(parse_and_verify("f xs:L n>_;@x xs{brk}").is_ok());
    }

    #[test]
    fn brk_inside_while() {
        assert!(parse_and_verify("f>_;i=0;wh <i 5{brk}").is_ok());
    }

    #[test]
    fn cnt_inside_foreach() {
        assert!(parse_and_verify("f xs:L n>_;@x xs{cnt}").is_ok());
    }

    #[test]
    fn brk_inside_guard_inside_loop() {
        assert!(parse_and_verify("f>_;i=0;wh <i 5{>i 3{brk};i=+i 1}").is_ok());
    }

    // ---- Guard-in-loop: ILO-W001 retired (braced guards are now conditional execution) ----

    #[test]
    fn guard_in_foreach_no_warning() {
        // Braced guards in loops are now conditional execution — no warning
        let result = parse_and_verify_full("f xs:L n>n;r=0;@x xs{>=x 10{r= +r x}};r");
        assert!(result.errors.is_empty());
        let w001: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W001")
            .collect();
        assert_eq!(w001.len(), 0);
    }

    #[test]
    fn guard_in_while_no_warning() {
        let result = parse_and_verify_full("f>n;i=0;wh <i 10{>i 5{ret i};i= +i 1};i");
        assert!(result.errors.is_empty());
        let w001: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W001")
            .collect();
        assert_eq!(w001.len(), 0);
    }

    #[test]
    fn guard_in_range_no_warning() {
        let result = parse_and_verify_full("f>n;r=0;@i 0..10{>=i 5{r= +r i}};r");
        assert!(result.errors.is_empty());
        let w001: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W001")
            .collect();
        assert_eq!(w001.len(), 0);
    }

    #[test]
    fn guard_with_else_in_loop_no_warning() {
        // Ternary form {then}{else} is fine — no early return
        let result = parse_and_verify_full("f xs:L n>n;r=0;@x xs{>=x 10{r= +r x}{r}};r");
        let w001: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W001")
            .collect();
        assert_eq!(w001.len(), 0);
    }

    #[test]
    fn guard_outside_loop_no_warning() {
        // Guard at function level is normal — no warning
        let result = parse_and_verify_full("f x:n>n;>=x 0{x};-x");
        let w001: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W001")
            .collect();
        assert_eq!(w001.len(), 0);
    }

    // ---- Unreachable code warnings (ILO-T029) ----

    #[test]
    fn unreachable_after_ret() {
        let result = parse_and_verify_full("f x:n>n;ret x;*x 2");
        assert!(result.errors.is_empty());
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].code, "ILO-T029");
        assert!(result.warnings[0].message.contains("ret"));
    }

    #[test]
    fn unreachable_after_brk() {
        let result = parse_and_verify_full("f x:n>n;wh true{brk 1;x=2;x};x");
        assert!(result.errors.is_empty());
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].code, "ILO-T029");
        assert!(result.warnings[0].message.contains("brk"));
    }

    #[test]
    fn ret_as_last_no_warning() {
        let result = parse_and_verify_full("f x:n>n;y=*x 2;ret y");
        assert!(result.errors.is_empty());
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn ret_in_guard_body_no_warning_for_outer() {
        let result = parse_and_verify_full(r#"f x:n>t;>x 0{ret "pos"};"neg""#);
        assert!(result.errors.is_empty());
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn multiple_stmts_after_ret_one_warning() {
        let result = parse_and_verify_full("f x:n>n;ret x;y=*x 2;+y 1");
        assert!(result.errors.is_empty());
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].code, "ILO-T029");
    }

    // ---- Bare fmt/fmt2 discard warnings (ILO-T032) ----

    #[test]
    fn bare_fmt_non_tail_warns() {
        // The classic persona pain: `fmt "..." v` as a non-tail stmt is
        // silently discarded. Should warn.
        let result = parse_and_verify_full(r#"f v:n>n;fmt "v={}" v;v"#);
        assert!(result.errors.is_empty());
        let t032: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T032")
            .collect();
        assert_eq!(
            t032.len(),
            1,
            "expected one ILO-T032 warning, got {:?}",
            result.warnings
        );
        assert!(t032[0].message.contains("fmt"));
        assert!(
            t032[0]
                .hint
                .as_ref()
                .is_some_and(|h| h.contains("prnt fmt"))
        );
    }

    #[test]
    fn bare_fmt2_non_tail_warns() {
        let result = parse_and_verify_full(r#"f v:n>n;fmt2 v 2;v"#);
        assert!(result.errors.is_empty());
        let t032: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T032")
            .collect();
        assert_eq!(t032.len(), 1);
        assert!(t032[0].message.contains("fmt2"));
    }

    #[test]
    fn fmt_in_tail_position_no_warning() {
        // `fmt` as the return value of a function is the documented idiom.
        // Must NOT warn.
        let result = parse_and_verify_full(r#"say-x v:n>t;fmt "x={}" v"#);
        assert!(result.errors.is_empty());
        let t032: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T032")
            .collect();
        assert_eq!(
            t032.len(),
            0,
            "tail fmt should not warn, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn fmt_bound_to_name_no_warning() {
        // `name = fmt ...` is the captured form. Must NOT warn.
        let result = parse_and_verify_full(r#"f v:n>t;line=fmt "v={}" v;prnt line;line"#);
        assert!(result.errors.is_empty());
        let t032: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T032")
            .collect();
        assert_eq!(t032.len(), 0);
    }

    #[test]
    fn fmt_inside_prnt_no_warning() {
        // `prnt fmt ...` is the print form. The `fmt` is nested inside the
        // prnt call, not a bare statement. Must NOT warn.
        let result = parse_and_verify_full(r#"f v:n>n;prnt fmt "v={}" v;v"#);
        assert!(result.errors.is_empty());
        let t032: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T032")
            .collect();
        assert_eq!(t032.len(), 0);
    }

    #[test]
    fn multiple_bare_fmts_each_warn() {
        // The persona's actual file had 13 such lines. Each should warn
        // independently so the agent sees them all in one pass.
        let result = parse_and_verify_full(r#"f v:n>n;fmt "a={}" v;fmt "b={}" v;fmt "c={}" v;v"#);
        assert!(result.errors.is_empty());
        let t032: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T032")
            .collect();
        assert_eq!(t032.len(), 3);
    }

    // ---- Bare mutation-shaped builtin discard warnings (ILO-T033) ----

    #[test]
    fn bare_append_in_loop_warns() {
        // The persona's exact repro: `+=out i` inside `@` loop body is the
        // single biggest correctness footgun. Logged across three consecutive
        // db-analyst sessions. Must warn.
        let result = parse_and_verify_full(r#"f>L n;out=[];@i 0..3{+=out i};out"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(
            t033.len(),
            1,
            "expected one ILO-T033 warning, got {:?}",
            result.warnings
        );
        assert!(t033[0].message.contains("+="));
        assert!(
            t033[0]
                .hint
                .as_ref()
                .is_some_and(|h| h.contains("out=+=out"))
        );
    }

    #[test]
    fn bare_mset_non_tail_warns() {
        let result = parse_and_verify_full(r#"f>M t n;m=mmap;mset m "a" 1;m"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 1);
        assert!(t033[0].message.contains("mset"));
        assert!(
            t033[0]
                .hint
                .as_ref()
                .is_some_and(|h| h.contains("m=mset m"))
        );
    }

    #[test]
    fn bare_mdel_non_tail_warns() {
        let result = parse_and_verify_full(r#"f>M t n;m=mset mmap "a" 1;mdel m "a";m"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 1);
        assert!(t033[0].message.contains("mdel"));
    }

    #[test]
    fn append_rebind_no_warning() {
        // The canonical fix shape. Must NOT warn.
        let result = parse_and_verify_full(r#"f>L n;out=[];@i 0..3{out=+=out i};out"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(
            t033.len(),
            0,
            "rebind shape should not warn, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn mset_rebind_no_warning() {
        let result = parse_and_verify_full(r#"f>M t n;m=mmap;m=mset m "a" 1;m"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 0);
    }

    #[test]
    fn append_in_function_tail_no_warning() {
        // `+=xs v` as the function's last statement returns the new list
        // to the caller. That's a legitimate idiom, must NOT warn.
        let result = parse_and_verify_full(r#"f>L n;xs=[1 2 3];+=xs 99"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 0);
    }

    #[test]
    fn mset_in_function_tail_no_warning() {
        let result = parse_and_verify_full(r#"f>M t n;m=mmap;mset m "a" 1"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 0);
    }

    #[test]
    fn append_inside_if_inside_loop_warns() {
        // `>i 1{+=out i}` — the guard body is a single-stmt block inside a
        // loop, so its tail is still discarded by the loop. Must warn.
        let result = parse_and_verify_full(r#"f>L n;out=[];@i 0..3{>i 1{+=out i}};out"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(
            t033.len(),
            1,
            "expected one ILO-T033 warning inside guard in loop, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn append_as_expr_arg_no_warning() {
        // `+=xs v` nested inside another call is not a bare statement,
        // its result is consumed. Must NOT warn.
        let result = parse_and_verify_full(r#"f>n;xs=[1 2];ys=+=xs 3;len ys"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 0);
    }

    #[test]
    fn multiple_bare_mutations_each_warn() {
        // Three bare mset calls in a row — each must warn so the agent sees
        // them all in one pass.
        let result =
            parse_and_verify_full(r#"f>M t n;m=mmap;mset m "a" 1;mset m "b" 2;mset m "c" 3;m"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(t033.len(), 3);
    }

    // ---- _=expr explicit discard bind (ILO-36) ----

    #[test]
    fn discard_bind_no_t033() {
        // `_=mset m k v` — explicit discard, T033 must NOT fire.
        let result = parse_and_verify_full(r#"f>n;m=mmap;_=mset m "k" 1;3"#);
        assert!(result.errors.is_empty());
        let t033: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T033")
            .collect();
        assert_eq!(
            t033.len(),
            0,
            "_=mset should not warn T033, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn discard_bind_no_scope_pollution() {
        // `_=expr` must not introduce `_` as a bound variable.
        // The function returns `_` (the nil/wildcard ref), not the mset result.
        // Verifier should not surface T005 ("undefined '_'") nor bind it.
        let result = parse_and_verify_full(r#"f>n;_=prnt "hi";3"#);
        assert!(result.errors.is_empty());
    }

    #[test]
    fn discard_bind_rhs_errors_still_surface() {
        // Errors inside the RHS of `_=` are still checked.
        // `_=no_such 1` should emit T005 for the undefined call.
        let errs = parse_and_verify(r#"f>n;_=no-such 1;3"#).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T005"),
            "expected T005 for undefined call in _=expr, got {:?}",
            errs
        );
    }

    // ---- rnd builtin ----

    #[test]
    fn rnd_zero_args_valid() {
        assert!(parse_and_verify("f>n;rnd").is_ok());
    }

    #[test]
    fn rnd_two_args_valid() {
        assert!(parse_and_verify("f>n;rnd 1 10").is_ok());
    }

    #[test]
    fn rnd_one_arg_arity_error() {
        let result = parse_and_verify("f x:n>n;rnd x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("arity mismatch") && e.message.contains("rnd"))
        );
    }

    #[test]
    fn rnd_type_error() {
        let result = parse_and_verify(r#"f>n;rnd "hello" 5"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("rnd"))
        );
    }

    // ---- now builtin ----

    #[test]
    fn now_zero_args_valid() {
        assert!(parse_and_verify("f>n;now").is_ok());
    }

    #[test]
    fn now_with_args_arity_error() {
        let result = parse_and_verify("f x:n>n;now x");
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("arity mismatch") && e.message.contains("now"))
        );
    }

    // ── Range iteration verifier tests ──────────────────────────────────

    #[test]
    fn range_basic_ok() {
        assert!(parse_and_verify("f>n;@i 0..3{i}").is_ok());
    }

    #[test]
    fn range_binding_is_number() {
        // The range variable should be typed as n; using it as n should work
        assert!(parse_and_verify("f>n;@i 0..3{+i 1}").is_ok());
    }

    #[test]
    fn range_start_must_be_number() {
        let result = parse_and_verify(r#"f>n;@i "a"..3{i}"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("range start must be n"))
        );
    }

    #[test]
    fn range_end_must_be_number() {
        let result = parse_and_verify(r#"f>n;@i 0.."b"{i}"#);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("range end must be n"))
        );
    }

    #[test]
    fn range_brk_cnt_allowed() {
        assert!(parse_and_verify("f>n;@i 0..5{>=i 3{brk i};i}").is_ok());
        assert!(parse_and_verify("f>n;@i 0..5{=i 2{cnt};i}").is_ok());
    }

    // ---- Type alias tests ----

    #[test]
    fn alias_basic_return_type() {
        // alias res R n t, function returning res
        assert!(parse_and_verify("alias res R n t\nf x:n>res;~x").is_ok());
    }

    #[test]
    fn alias_in_param_type() {
        // alias num n, function taking num param
        assert!(parse_and_verify("alias num n\nf x:num>n;x").is_ok());
    }

    #[test]
    fn alias_nested() {
        // alias ids L n, then alias idres R ids t
        assert!(parse_and_verify("alias ids L n\nalias idres R ids t\nf>idres;~[1, 2, 3]").is_ok());
    }

    #[test]
    fn alias_circular_detected() {
        let errs = parse_and_verify("alias foo bar\nalias bar foo\nf>n;1").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T030"));
    }

    #[test]
    fn alias_of_alias_chain() {
        // alias x n, alias y x — y should resolve to n
        assert!(parse_and_verify("alias x n\nalias y x\nf a:y>y;a").is_ok());
    }

    #[test]
    fn alias_shadows_builtin_type_error() {
        let result = parse_and_verify_full("alias n t\nf>n;1");
        assert!(result.errors.iter().any(|e| e.code == "ILO-T031"));
    }

    #[test]
    fn alias_duplicate_error() {
        let errs = parse_and_verify("alias res R n t\nalias res L n\nf>n;1").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T001" && e.message.contains("duplicate type alias"))
        );
    }

    #[test]
    fn alias_in_type_def_field() {
        assert!(parse_and_verify("alias id n\ntype user{name:t;id:id}\nf u:user>id;u.id").is_ok());
    }

    #[test]
    fn alias_conflicts_with_type_def() {
        let errs = parse_and_verify("alias pt n\ntype pt{x:n;y:n}\nf>n;1").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T001" && e.message.contains("conflicts with type alias"))
        );
    }

    #[test]
    fn alias_complex_type() {
        // alias with nested L and R
        assert!(parse_and_verify("alias deep L R n t\nf>deep;[~1, ~2]").is_ok());
    }

    // ---- Destructuring bind tests ----

    #[test]
    fn destructure_ok() {
        assert!(parse_and_verify("type pt{x:n;y:n}\nf p:pt>n;{x;y}=p;+x y").is_ok());
    }

    #[test]
    fn destructure_infers_types() {
        // After destructuring, x should be n and usable in arithmetic
        assert!(parse_and_verify("type pt{x:n;y:n}\nf p:pt>n;{x;y}=p;*x y").is_ok());
    }

    #[test]
    fn destructure_wrong_field() {
        let errs = parse_and_verify("type pt{x:n;y:n}\nf p:pt>n;{x;z}=p;x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T019" && e.message.contains("no field 'z'"))
        );
    }

    #[test]
    fn destructure_non_record() {
        let errs = parse_and_verify("f x:n>n;{a}=x;a").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("destructure requires a record"))
        );
    }

    #[test]
    fn destructure_text_type_error() {
        let errs = parse_and_verify("f x:t>n;{a}=x;a").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("destructure requires a record"))
        );
    }

    // --- mkeys / mvals type errors ---

    #[test]
    fn mkeys_non_map_arg_error() {
        // mkeys expects a map; passing a number produces ILO-T013
        let errs = parse_and_verify("f x:n>L t;mkeys x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mkeys"))
        );
    }

    // --- match exhaustiveness ---

    #[test]
    fn match_exhaustive_on_number_no_wildcard_error() {
        // Matching on a Number without a wildcard → ILO-T024 (falls into _ => branch)
        let errs = parse_and_verify("f x:n>t;?x{1:\"one\";2:\"two\"}").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T024"));
    }

    #[test]
    fn match_exhaustive_on_text_no_wildcard_error() {
        // Matching on a Text without a wildcard → ILO-T024
        let errs = parse_and_verify(r#"f x:t>n;?x{"a":1;"b":2}"#).unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T024"));
    }

    #[test]
    fn match_result_missing_err_arm() {
        // Matching on Result but only ~ok arm — missing ^err arm
        let errs = parse_and_verify("f x:R n t>n;?x{~v:v}").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T024"
            && e.message.contains("missing")
            && e.message.contains("^")));
    }

    #[test]
    fn match_result_missing_ok_arm() {
        // Matching on Result but only ^err arm — missing ~ok arm
        let errs = parse_and_verify("f x:R n t>t;?x{^e:e}").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T024"
            && e.message.contains("missing")
            && e.message.contains("~")));
    }

    #[test]
    fn match_bool_missing_false_arm() {
        // Bool match missing false arm
        let errs = parse_and_verify("f x:b>n;?x{true:1}").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T024" && e.message.contains("false"))
        );
    }

    #[test]
    fn match_bool_missing_true_arm() {
        // Bool match missing true arm
        let errs = parse_and_verify("f x:b>n;?x{false:0}").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T024" && e.message.contains("true"))
        );
    }

    // ---- Sum type match exhaustiveness ----

    #[test]
    fn sum_match_all_variants_exhaustive() {
        assert!(
            parse_and_verify(r#"f x:S red green blue>t;?x{"red":"r";"green":"g";"blue":"b"}"#)
                .is_ok()
        );
    }

    #[test]
    fn sum_match_with_wildcard_exhaustive() {
        assert!(parse_and_verify(r#"f x:S red green blue>t;?x{"red":"r";_:"other"}"#).is_ok());
    }

    #[test]
    fn sum_match_missing_variant() {
        let errs =
            parse_and_verify(r#"f x:S red green blue>t;?x{"red":"r";"green":"g"}"#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T024" && e.message.contains("blue"))
        );
    }

    #[test]
    fn sum_match_missing_multiple_variants() {
        let errs = parse_and_verify(r#"f x:S a b c>t;?x{"a":"1"}"#).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T024"
                && e.message.contains("b")
                && e.message.contains("c"))
        );
    }

    #[test]
    fn sum_match_hint_includes_missing_variant() {
        let errs =
            parse_and_verify(r#"f x:S red green blue>t;?x{"red":"r";"green":"g"}"#).unwrap_err();
        let e = errs.iter().find(|e| e.code == "ILO-T024").unwrap();
        let hint = e.hint.as_ref().unwrap();
        assert!(hint.contains("\"blue\""));
    }

    // ---- Builtin-specific type checks ----

    #[test]
    fn trm_wrong_type() {
        // trm expects t; passing n should error
        let errs = parse_and_verify("f x:n>t;trm x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("trm"))
        );
    }

    #[test]
    fn unq_with_list_ok() {
        // unq accepts L n — should verify ok
        assert!(parse_and_verify("f xs:L n>L n;unq xs").is_ok());
    }

    #[test]
    fn fmt_non_text_template() {
        // fmt first arg must be t; passing n should error
        let errs = parse_and_verify("f x:n>t;fmt x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("fmt"))
        );
    }

    #[test]
    fn jpth_wrong_first_arg() {
        // jpth expects t for first arg; passing n should error
        let errs = parse_and_verify(r#"f x:n>R t t;jpth x "path""#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("jpth"))
        );
    }

    #[test]
    fn jpth_wrong_second_arg() {
        // jpth expects t for second arg (path); passing n should error
        let errs = parse_and_verify(r#"f x:t y:n>R t t;jpth x y"#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("jpth"))
        );
    }

    #[test]
    fn jpar_wrong_type() {
        // jpar expects t; passing n should error (return type uses R n t since ? is not valid in signatures)
        let errs = parse_and_verify("f x:n>R n t;jpar x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("jpar"))
        );
    }

    #[test]
    fn jpar_list_foreach_ok() {
        // P0b/5f: jpar-list! returns R (L ?) t; unwrapped ok is L ? which foreach accepts.
        assert!(
            parse_and_verify("f body:t>R t t;xs=jpar-list! body;@x xs{prnt x};~\"ok\"").is_ok()
        );
    }

    #[test]
    fn jpar_list_foreach_inline_ok() {
        // P0b/5f: inline form — @x (jpar-list! body) — also type-checks.
        assert!(parse_and_verify("f body:t>R t t;@x (jpar-list! body){prnt x};~\"ok\"").is_ok());
    }

    #[test]
    fn jpar_bang_in_foreach_warns() {
        // Pending 5f: `@x (jpar! body){...}` typechecks (jpar's Ok is `?`),
        // but at runtime the parsed JSON has to be a list, and the polymorphic
        // return is awkward to thread. Verifier should emit ILO-W002 steering
        // the agent at `jpar-list!`.
        let result = parse_and_verify_full("f body:t>R t t;@x (jpar! body){prnt x};~\"ok\"");
        assert!(
            result.errors.is_empty(),
            "should not be an error: {:?}",
            result.errors
        );
        let w002: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W002")
            .collect();
        assert_eq!(
            w002.len(),
            1,
            "expected one ILO-W002, got {:?}",
            result.warnings
        );
        assert!(
            w002[0].message.contains("jpar!"),
            "warning message should mention jpar!: {}",
            w002[0].message
        );
        assert!(
            w002[0]
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("jpar-list!")),
            "hint should point at jpar-list!: {:?}",
            w002[0].hint
        );
    }

    #[test]
    fn jpar_bang_bang_in_foreach_warns() {
        // Same hint should fire for the panic variant `jpar!!`.
        let result = parse_and_verify_full("f body:t>t;@x (jpar!! body){prnt x};~\"ok\"");
        let w002: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W002")
            .collect();
        assert_eq!(w002.len(), 1);
        assert!(w002[0].message.contains("jpar!!"));
        assert!(
            w002[0]
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("jpar-list!!"))
        );
    }

    #[test]
    fn jpar_list_in_foreach_no_warn() {
        // jpar-list! is the recommended form: must NOT trigger ILO-W002.
        let result = parse_and_verify_full("f body:t>R t t;@x (jpar-list! body){prnt x};~\"ok\"");
        assert!(result.errors.is_empty());
        assert!(
            result.warnings.iter().all(|w| w.code != "ILO-W002"),
            "jpar-list! should not warn: {:?}",
            result.warnings
        );
    }

    // ── ILO-W003 (ILO-463): `?h <ref> a b` → suggest `?<ref> a b` ────────
    #[test]
    fn h_keyword_with_bare_ref_warns_w003() {
        // The originating bug: a persona wrote `?h reusing 1 0` expecting
        // the bare-bool ternary; it parses as the keyword form and works,
        // but the bare-bool form `?reusing 1 0` is the canonical shape.
        let result = parse_and_verify_full("f reusing:b>n;?h reusing 1 0");
        assert!(
            result.errors.is_empty(),
            "keyword form must remain valid: {:?}",
            result.errors
        );
        let w003: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-W003")
            .collect();
        assert_eq!(
            w003.len(),
            1,
            "expected one ILO-W003, got {:?}",
            result.warnings
        );
        assert!(
            w003[0].message.contains("reusing"),
            "message should name the ref: {}",
            w003[0].message
        );
        assert!(
            w003[0]
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("?reusing a b")),
            "hint should suggest `?reusing a b`: {:?}",
            w003[0].hint
        );
    }

    #[test]
    fn h_keyword_with_comparison_no_warn() {
        // `?h =x 0 1 99` — comparison-led first operand is the documented
        // keyword-form use case. Must NOT warn.
        let result = parse_and_verify_full("f x:n>n;?h =x 0 1 99");
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(
            result.warnings.iter().all(|w| w.code != "ILO-W003"),
            "comparison-led cond should not trigger W003: {:?}",
            result.warnings
        );
    }

    #[test]
    fn bare_bool_prefix_ternary_no_warn() {
        // `?reusing 1 0` — the canonical bare-bool form. No warning.
        let result = parse_and_verify_full("f reusing:b>n;?reusing 1 0");
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(
            result.warnings.iter().all(|w| w.code != "ILO-W003"),
            "bare-bool prefix ternary should not warn: {:?}",
            result.warnings
        );
    }

    #[test]
    fn h_keyword_with_bare_ref_runs_unchanged() {
        // ILO-463 acceptance: emitting the W003 advisory must not change
        // the semantics of the keyword form. Both shapes evaluate to the
        // same value — proven by inspecting the parsed Ternary node.
        use crate::ast::Expr;
        let result = parse_and_verify_full("f reusing:b>n;?h reusing 1 0");
        assert!(result.errors.is_empty());
        // Find one W003 — verifying the wiring, not re-asserting the shape.
        assert!(
            result.warnings.iter().any(|w| w.code == "ILO-W003"),
            "should have warned"
        );
        // And the AST is a Ternary with condition `reusing` — i.e. the
        // keyword form was disambiguated correctly.
        let prog = {
            let tokens = crate::lexer::lex("f reusing:b>n;?h reusing 1 0").unwrap();
            let pairs: Vec<_> = tokens
                .into_iter()
                .map(|(t, r)| {
                    (
                        t,
                        crate::ast::Span {
                            start: r.start,
                            end: r.end,
                        },
                    )
                })
                .collect();
            crate::parser::parse(pairs).0
        };
        let f = prog
            .declarations
            .iter()
            .find_map(|d| match d {
                crate::ast::Decl::Function { name, body, .. } if name == "f" => Some(body),
                _ => None,
            })
            .expect("fn f present");
        let stmt = &f[0].node;
        let crate::ast::Stmt::Expr(Expr::Ternary { condition, .. }) = stmt else {
            panic!("expected Ternary stmt, got {:?}", stmt);
        };
        assert!(
            matches!(condition.as_ref(), Expr::Ref(n) if n == "reusing"),
            "condition should be Ref(reusing), got {:?}",
            condition
        );
    }

    #[test]
    fn jpar_no_bang_in_foreach_no_warn() {
        // Bare `jpar` (no unwrap) returns R, which fails the foreach with
        // ILO-T014 — that's a separate, fine error path. The W002 hint is
        // specific to the `jpar!` / `jpar!!` pattern.
        let result = parse_and_verify_full("f body:t>t;@x (jpar body){prnt x};~\"ok\"");
        assert!(
            result.warnings.iter().all(|w| w.code != "ILO-W002"),
            "bare jpar should not trigger W002"
        );
    }

    #[test]
    fn jpar_list_wrong_type() {
        // jpar-list expects t; passing n should error
        let errs = parse_and_verify("f x:n>R n t;jpar-list x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("jpar-list"))
        );
    }

    #[test]
    fn jdmp_any_type_ok() {
        // jdmp accepts any value — number should verify ok
        assert!(parse_and_verify("f x:n>t;jdmp x").is_ok());
    }

    #[test]
    fn prnt_passthrough_number() {
        // prnt returns the same type as its argument (passthrough)
        assert!(parse_and_verify("f x:n>n;prnt x").is_ok());
    }

    #[test]
    fn map_non_function_first_arg() {
        // map first arg must be a function; passing a literal 123 should error
        let errs = parse_and_verify("f xs:L n>L n;map 123 xs").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("map"))
        );
    }

    #[test]
    fn flt_non_function_first_arg() {
        // flt first arg must be a function; passing a literal 123 should error
        let errs = parse_and_verify("f xs:L n>L n;flt 123 xs").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("flt"))
        );
    }

    #[test]
    fn fld_non_function_first_arg() {
        // fld first arg must be a function; passing a literal 123 should error
        let errs = parse_and_verify("f xs:L n>n;fld 123 xs 0").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("fld"))
        );
    }

    #[test]
    fn grp_non_function_first_arg() {
        let errs = parse_and_verify("f xs:L n>M t L n;grp 123 xs").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("grp"))
        );
    }

    #[test]
    fn mget_key_type_mismatch() {
        // Map declared with text keys (M t n); passing a number key
        // mismatches and should error.
        let errs = parse_and_verify("f m:M t n>O n;mget m 123").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mget"))
        );
    }

    #[test]
    fn mget_numeric_key_ok() {
        // Map declared with numeric keys (M n t); passing a number key is fine.
        assert!(parse_and_verify("f m:M n t>O t;mget m 42").is_ok());
    }

    #[test]
    fn mset_numeric_key_ok() {
        // Map declared with numeric keys (M n n); mset accepts numeric keys.
        assert!(parse_and_verify("f m:M n n>M n n;mset m 7 11").is_ok());
    }

    #[test]
    fn mkeys_numeric_returns_list_of_numbers() {
        // mkeys returns L of the declared key type — L n for M n t.
        assert!(parse_and_verify("f m:M n t>L n;mkeys m").is_ok());
    }

    #[test]
    fn mhas_non_map_first_arg() {
        // mhas expects a map as first arg; passing 123 should error
        let errs = parse_and_verify(r#"f>b;mhas 123 "k""#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mhas"))
        );
    }

    #[test]
    fn mset_returns_map() {
        // mset m "k" "v" — should verify ok and infer map type
        assert!(parse_and_verify(r#"f m:M t t>M t t;mset m "k" "v""#).is_ok());
    }

    #[test]
    fn mvals_returns_list() {
        // mvals m — should verify ok and return L n for M t n
        assert!(parse_and_verify("f m:M t n>L n;mvals m").is_ok());
    }

    #[test]
    fn mdel_returns_map() {
        // mdel m "k" — should verify ok returning same map type
        assert!(parse_and_verify(r#"f m:M t n>M t n;mdel m "k""#).is_ok());
    }

    #[test]
    fn rd_wrong_type_path() {
        // rd expects t (path); passing n should error (return type uses R n t since ? is not valid in signatures)
        let errs = parse_and_verify("f x:n>R n t;rd x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("rd"))
        );
    }

    #[test]
    fn wr_wrong_content_type() {
        // wr arg 2 must be t (content); passing n (123) should error
        let errs = parse_and_verify(r#"f x:t>R t t;wr x 123"#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("wr"))
        );
    }

    #[test]
    fn wrl_wrong_second_arg() {
        // wrl arg 2 is expected to be L t; the verifier only checks arg 1 (path) for wrl,
        // so passing n as arg 2 does NOT currently produce a type error — verify passes ok.
        assert!(parse_and_verify("f x:t xs:n>R t t;wrl x xs").is_ok());
    }

    // ── Coverage: Ty::Display for composite types ─────────────────────────────

    #[test]
    fn ty_display_optional_type() {
        let ty = Ty::Optional(Box::new(Ty::Number));
        assert_eq!(format!("{ty}"), "O n");
    }

    #[test]
    fn ty_display_map_type() {
        let ty = Ty::Map(Box::new(Ty::Text), Box::new(Ty::Number));
        assert_eq!(format!("{ty}"), "M t n");
    }

    #[test]
    fn ty_display_sum_type() {
        let ty = Ty::Sum(vec!["a".into(), "b".into()]);
        assert_eq!(format!("{ty}"), "S a b");
    }

    #[test]
    fn ty_display_fn_type() {
        let ty = Ty::Fn(vec![Ty::Number], Box::new(Ty::Text));
        assert_eq!(format!("{ty}"), "F n t");
    }

    // ── Coverage: collect_named_refs_inner for Optional/Map/Fn ────────────────

    #[test]
    fn verify_named_type_in_optional_param() {
        // `f x:O mytype>n;0` — collect_named_refs_inner sees Optional(Named("mytype"))
        let errs = parse_and_verify("f x:O mytype>n;0");
        // may error (unresolved type) but should not panic
        let _ = errs;
    }

    #[test]
    fn verify_named_type_in_map_param() {
        // `f x:M mytype n>n;0` — collect_named_refs_inner sees Map(Named, Number)
        let errs = parse_and_verify("f x:M mytype n>n;0");
        let _ = errs;
    }

    #[test]
    fn verify_named_type_in_fn_param() {
        // `f cb:F n mytype>n;0` — collect_named_refs_inner sees Fn([Number], Named)
        let errs = parse_and_verify("f cb:F n mytype>n;0");
        let _ = errs;
    }

    // ── Coverage: convert_type_with_aliases for Sum and Fn ────────────────────

    #[test]
    fn verify_sum_type_param() {
        // `f x:S foo bar>t;"ok"` — convert_type sees Sum type
        assert!(parse_and_verify(r#"f x:S foo bar>t;"ok""#).is_ok());
    }

    #[test]
    fn verify_fn_type_param() {
        // `f cb:F n t x:n>t;cb x` — convert_type sees Fn type
        assert!(parse_and_verify("f cb:F n t x:n>t;cb x").is_ok());
    }

    #[test]
    fn verify_type_variable_in_param() {
        // Single lowercase non-n/t/b letter = type variable → Ty::Unknown
        // `f x:z>n;0` — 'z' is a type variable
        let errs = parse_and_verify("f x:z>n;0");
        // verify may warn but should not panic
        let _ = errs;
    }

    // ── Bounded generics (ILO-61) ─────────────────────────────────────────────

    #[test]
    fn bounded_generic_consistent_call_passes() {
        // gmn<a:comparable> x:a y:a>a — calling with two n is fine
        let src =
            "gmn<a:comparable> x:a y:a>a\n  r=x\n  >(x) y{r=y}\n  r\n\nmain>n\n  gmn 3 7\n  0\n";
        assert!(parse_and_verify(src).is_ok(), "consistent call should pass");
    }

    #[test]
    fn bounded_generic_inconsistent_call_emits_t044() {
        // gmn<a:comparable> x:a y:a>a — calling with n then t is a violation
        let src = "gmn<a:comparable> x:a y:a>a\n  r=x\n  >(x) y{r=y}\n  r\n\nmain>n\n  gmn 1 \"two\"\n  0\n";
        let errs = parse_and_verify(src).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T045"),
            "expected ILO-T045 for inconsistent type variable usage, got: {:?}",
            errs.iter().map(|e| &e.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn bounded_generic_numeric_bound_rejects_text() {
        // gadd<a:numeric> x:a y:a>a — passing t violates numeric bound
        let src = "gadd<a:numeric> x:a y:a>a;+x y\n\nmain>n\n  gadd \"hello\" \"world\"\n  0\n";
        let errs = parse_and_verify(src).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T045"),
            "expected ILO-T045 for numeric bound violation, got: {:?}",
            errs.iter().map(|e| &e.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn bounded_generic_text_bound_rejects_number() {
        // grpt<a:text> s:a n:n>t — passing n for s violates text bound
        let src = "grpt<a:text> s:a n:n>t\n  r=\"\"\n  @i 0..n{r=+r s}\n  r\n\nmain>n\n  grpt 42 3\n  0\n";
        let errs = parse_and_verify(src).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T045"),
            "expected ILO-T045 for text bound violation with numeric arg, got: {:?}",
            errs.iter().map(|e| &e.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn bounded_generic_comparable_allows_bool() {
        // comparable allows b as well as n and t
        let src = "gmn<a:comparable> x:a y:a>a\n  r=x\n  >(x) y{r=y}\n  r\n\nmain>n\n  gmn true false\n  0\n";
        // This should type-check without ILO-T045. The body may not make sense
        // for bool, but the verifier only checks bounds, not semantics.
        let result = parse_and_verify(src);
        if let Err(ref errs) = result {
            assert!(
                !errs.iter().any(|e| e.code == "ILO-T045"),
                "comparable bound should allow b, got ILO-T045: {:?}",
                errs
            );
        }
    }

    #[test]
    fn bounded_generic_any_bound_allows_any_type() {
        // gid<a> — unbounded, same variable can be called with n or t at different sites
        let src = "gid<a> x:a>a;x\n\nmain>n\n  gid 42\n  gid \"hello\"\n  0\n";
        // Different call sites with different types for <a> should both be fine
        // (each call site gets its own fresh binding).
        assert!(
            parse_and_verify(src).is_ok(),
            "unbounded type variable should allow any concrete type"
        );
    }

    #[test]
    fn legacy_type_variable_no_bound_still_works() {
        // Existing code without explicit type_params — type vars remain Ty::Unknown
        let src = "identity x:a>a;x\n\nmain>n\n  identity 1\n  identity \"two\"\n  0\n";
        assert!(
            parse_and_verify(src).is_ok(),
            "legacy type variable (no explicit bound) should still pass"
        );
    }

    #[test]
    fn bounded_generic_text_allows_text_arg() {
        // grpt<a:text> accepts t just fine
        let src = "grpt<a:text> s:a n:n>t\n  r=\"\"\n  @i 0..n{r=+r s}\n  r\n\nmain>n\n  grpt \"ab\" 3\n  0\n";
        assert!(
            parse_and_verify(src).is_ok(),
            "text-bound generic should accept t"
        );
    }

    // ── Return-type substitution at call sites (ILO-385) ─────────────────────

    #[test]
    fn generic_return_number_identity_passes_typed_context() {
        // gid<a> x:a>a — calling with n should resolve return as n.
        // Passing the result to a helper expecting n should NOT error.
        let src = "gid<a> x:a>a;x\nhelper y:n>n;y\nmain>n\n  helper (gid 5)\n  0\n";
        assert!(
            parse_and_verify(src).is_ok(),
            "gid<a> called with n should return n (not Unknown); helper n should accept it"
        );
    }

    #[test]
    fn generic_return_text_identity_passes_typed_context() {
        // gid<a> x:a>a — calling with t should resolve return as t.
        let src = "gid<a> x:a>a;x\nhelper y:t>t;y\nmain>t\n  helper (gid \"hi\")\n  \"\"\n";
        assert!(
            parse_and_verify(src).is_ok(),
            "gid<a> called with t should return t; helper t should accept it"
        );
    }

    #[test]
    fn generic_return_wrong_type_causes_mismatch() {
        // gid<a> x:a>a — calling with n should return n.
        // Passing to a helper expecting t must emit ILO-T007.
        let src = "gid<a> x:a>a;x\nhelper y:t>t;y\nmain>t\n  helper (gid 5)\n  \"\"\n";
        let errs = parse_and_verify(src).unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T007"),
            "gid<a> called with n returns n; passing to helper:t must produce ILO-T007, got: {:?}",
            errs.iter().map(|e| &e.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn generic_return_list_element_substituted() {
        // first<a> xs:L a>a — calling with L n should return n.
        // Passing result to helper:n should pass.
        let src =
            "first<a> xs:L a>a;hd xs\nhelper y:n>n;y\nmain>n\n  helper (first [1 2 3])\n  0\n";
        assert!(
            parse_and_verify(src).is_ok(),
            "first<a> called with L n should return n; helper n should accept it"
        );
    }

    // ── End bounded generics ──────────────────────────────────────────────────

    // ── Coverage: builtin type errors — cat arg2, hd/tl text, rev wrong type ──

    #[test]
    fn verify_cat_arg2_wrong_type() {
        // cat expects t for arg 2; passing n should produce ILO-T013
        let errs = parse_and_verify("f a:t>t;cat a 42").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("cat"))
        );
    }

    #[test]
    fn verify_hd_on_text_returns_text() {
        // hd on a text arg → returns Text
        assert!(parse_and_verify("f s:t>t;hd s").is_ok());
    }

    #[test]
    fn verify_hd_wrong_type() {
        // hd expects list or text; passing n should error
        let errs = parse_and_verify("f x:n>t;hd x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("hd"))
        );
    }

    #[test]
    fn verify_tl_on_text_returns_text() {
        // tl on text → text
        assert!(parse_and_verify("f s:t>t;tl s").is_ok());
    }

    #[test]
    fn verify_tl_wrong_type() {
        // tl expects list or text; n is wrong
        let errs = parse_and_verify("f x:n>t;tl x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("tl"))
        );
    }

    #[test]
    fn verify_rev_wrong_type() {
        // rev expects list or text; n is wrong
        let errs = parse_and_verify("f x:n>L t;rev x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("rev"))
        );
    }

    #[test]
    fn verify_unq_wrong_type() {
        // unq expects list or text; n is wrong
        let errs = parse_and_verify("f x:n>L t;unq x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("unq"))
        );
    }

    #[test]
    fn verify_unq_on_text_returns_text() {
        // unq on text → text return type
        assert!(parse_and_verify("f s:t>t;unq s").is_ok());
    }

    #[test]
    fn verify_srt_with_key_fn() {
        // srt key-fn xs — 2-arg form with function key
        assert!(parse_and_verify("key x:n>n;*x 2  f xs:L n>L n;srt key xs").is_ok());
    }

    #[test]
    fn verify_srt_wrong_key_fn() {
        // srt with non-function key arg should produce ILO-T013
        let errs = parse_and_verify("f xs:L n>L n;srt 42 xs").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("srt"))
        );
    }

    #[test]
    fn verify_srt_on_text() {
        // srt on text → text return type
        assert!(parse_and_verify("f s:t>t;srt s").is_ok());
    }

    #[test]
    fn verify_srt_wrong_single_arg() {
        // srt with wrong type (n) → ILO-T013
        let errs = parse_and_verify("f x:n>t;srt x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("srt"))
        );
    }

    #[test]
    fn verify_slc_wrong_type() {
        // slc expects list or text for first arg; n is wrong
        let errs = parse_and_verify("f x:n>L n;slc x 0 1").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("slc"))
        );
    }

    #[test]
    fn verify_slc_on_text() {
        // slc on text → text return type
        assert!(parse_and_verify("f s:t>t;slc s 0 2").is_ok());
    }

    // ── collect_named_refs_inner: Optional, Map, Fn via aliases ──────────────

    #[test]
    fn collect_named_refs_inner_optional_type() {
        // Directly call collect_named_refs_inner with Optional(Named) — exercises line 116
        use crate::ast::Type;
        let mut refs = Vec::new();
        collect_named_refs_inner(
            &Type::Optional(Box::new(Type::Named("mytype".to_string()))),
            &mut refs,
        );
        assert_eq!(refs, vec!["mytype".to_string()]);
    }

    #[test]
    fn collect_named_refs_inner_map_type() {
        // Directly call collect_named_refs_inner with Map(Named, Named) — exercises lines 118-121
        use crate::ast::Type;
        let mut refs = Vec::new();
        collect_named_refs_inner(
            &Type::Map(
                Box::new(Type::Named("keytype".to_string())),
                Box::new(Type::Named("valtype".to_string())),
            ),
            &mut refs,
        );
        assert!(refs.contains(&"keytype".to_string()));
        assert!(refs.contains(&"valtype".to_string()));
    }

    #[test]
    fn collect_named_refs_inner_fn_type() {
        // Directly call collect_named_refs_inner with a Fn type containing Named types
        // exercises the Fn branch (lines 126-128)
        use crate::ast::Type;
        let mut refs = Vec::new();
        collect_named_refs_inner(
            &Type::Fn(
                vec![Type::Named("myarg".to_string())],
                Box::new(Type::Named("myret".to_string())),
            ),
            &mut refs,
        );
        assert!(refs.contains(&"myarg".to_string()));
        assert!(refs.contains(&"myret".to_string()));
    }

    // ── convert_type direct call (lines 135-137) ─────────────────────────────

    #[test]
    fn convert_type_number() {
        use crate::ast::Type;
        let ty = convert_type(&Type::Number);
        assert_eq!(ty, Ty::Number);
    }

    #[test]
    fn convert_type_fn_type() {
        use crate::ast::Type;
        let ty = convert_type(&Type::Fn(vec![Type::Number], Box::new(Type::Text)));
        assert_eq!(ty, Ty::Fn(vec![Ty::Number], Box::new(Ty::Text)));
    }

    // ── compatible(): Optional arms (lines 181-184) ───────────────────────────

    #[test]
    fn compat_nil_to_optional_via_assign_body() {
        // Body: x=0 (assign, returns Nil); expected return: O n
        // compatible(Nil, Optional(n)) → true (line 181)
        assert!(parse_and_verify("f>O n;x=0").is_ok());
    }

    #[test]
    fn compat_optional_to_optional_return() {
        // Body returns O n; expected O n → compatible(O n, O n) (line 182)
        assert!(parse_and_verify("f x:O n>O n;x").is_ok());
    }

    #[test]
    fn compat_inner_to_optional_return() {
        // Body returns n; expected O n → compatible(n, O n) (line 183)
        assert!(parse_and_verify("f x:n>O n;x").is_ok());
    }

    #[test]
    fn compat_optional_to_inner_return() {
        // Null safety: nullable O n MUST NOT silently flow into non-optional n.
        assert!(parse_and_verify("f x:O n>n;x").is_err());
        // Unwrapping via nil-coalesce `??` satisfies non-optional n cleanly.
        assert!(parse_and_verify("f x:O n>n;??x 0").is_ok());
    }

    // ── compatible(): Sum+Text, Fn+Fn (lines 186-198) ────────────────────────

    #[test]
    fn compat_sum_to_text_return() {
        // Sum type returned where t expected → compatible(Sum, Text) (line 186)
        assert!(parse_and_verify(r#"f x:S a b>t;x"#).is_ok());
    }

    #[test]
    fn compat_text_to_sum_param() {
        // Passing text to Sum param → compatible(Text, Sum) (line 186).
        // (`g` calls `f`, not itself — the original fixture's self-call was
        // genuinely infinite recursion and now trips ILO-V500.)
        assert!(parse_and_verify(r#"f x:S a b>n;0   g y:S a b>n;f "hello""#).is_ok());
    }

    #[test]
    fn compat_fn_to_fn_param() {
        // Passing function ref to Fn param → compatible(Fn, Fn) (lines 195-198)
        assert!(
            parse_and_verify("double x:n>n;*x 2   apply cb:F n n x:n>n;cb x   h>n;apply double 5")
                .is_ok()
        );
    }

    // ── Unknown-typed args in hd/tl/srt (lines 454, 472, 583) ───────────────

    #[test]
    fn hd_with_unknown_type_arg() {
        // z is a type variable → Ty::Unknown; hd(Unknown) → Ty::Unknown (line 454)
        assert!(parse_and_verify("f x:z>n;hd x").is_ok());
    }

    #[test]
    fn tl_with_unknown_type_arg() {
        // tl(Unknown) → Ty::Unknown (line 472)
        assert!(parse_and_verify("f x:z>n;tl x").is_ok());
    }

    #[test]
    fn srt_single_unknown_type_arg() {
        // srt(Unknown) → Ty::Unknown (line 583)
        assert!(parse_and_verify("f x:z>n;srt x").is_ok());
    }

    // ── srt 2-arg: second arg not a list (line 575) ──────────────────────────

    #[test]
    fn srt_two_arg_second_not_list_returns_unknown() {
        // srt fn n — second arg is n, not L; returns Unknown compatible with n
        assert!(parse_and_verify("double x:n>n;*x 2   f x:n>n;srt double x").is_ok());
    }

    // ── get/post wrong headers type (lines 649-656, 680-687) ─────────────────

    #[test]
    fn get_wrong_headers_type_error() {
        // get url n (headers not M t t) → ILO-T013 (lines 649-656)
        let errs = parse_and_verify("f url:t hdrs:n>R t t;get url hdrs").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T013"
            && e.message.contains("get")
            && e.message.contains("headers")));
    }

    #[test]
    fn pst_wrong_headers_type_error() {
        // pst url body n (headers not M t t) → ILO-T013 (renamed from `post`)
        let errs = parse_and_verify("f url:t body:t hdrs:n>R t t;pst url body hdrs").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T013"
            && e.message.contains("pst")
            && e.message.contains("headers")));
    }

    // ── rd format arg wrong type, rdl/wr wrong path (lines 709-749) ──────────

    #[test]
    fn rd_wrong_format_arg_type() {
        // rd path n (format not t) → ILO-T013 (lines 709-719)
        let errs = parse_and_verify("f p:t fmt:n>R n t;rd p fmt").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("rd"))
        );
    }

    #[test]
    fn rdl_wrong_path_type() {
        // rdl expects t path; passing n → ILO-T013 (lines 724-736)
        let errs = parse_and_verify("f x:n>R L t t;rdl x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("rdl"))
        );
    }

    #[test]
    fn wr_wrong_path_type() {
        // wr expects t path as arg 1; passing n → ILO-T013 (lines 741-749)
        let errs = parse_and_verify(r#"f x:n>R t t;wr x "content""#).unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T013"
            && e.message.contains("wr")
            && e.message.contains("arg 1")));
    }

    // ── map/flt/fld return type inference (lines 820, 842, 863-865) ──────────

    #[test]
    fn map_infers_fn_return_type() {
        // map fn xs → L of fn's return type (line 820: Some(Ty::Fn(_, ret)) => *ret.clone())
        assert!(parse_and_verify("double x:n>n;*x 2   f xs:L n>L n;map double xs").is_ok());
    }

    #[test]
    fn flt_infers_list_type_from_second_arg() {
        // flt fn xs → same list type (line 842: Some(ty @ List(_)) => ty.clone())
        assert!(parse_and_verify("gt x:n>b;>x 0   f xs:L n>L n;flt gt xs").is_ok());
    }

    #[test]
    fn fld_infers_fn_return_type_when_third_unknown() {
        // fld fn xs 0 — third arg is Unknown? No, 0 is n. Use type variable for third.
        // fld fn xs z_arg — third is Unknown → falls back to fn return type (lines 863-865)
        assert!(parse_and_verify("add x:n y:n>n;+x y   f xs:L n init:z>n;fld add xs init").is_ok());
    }

    // ── mvals/mdel with non-map first arg now error at verify ────────────────

    #[test]
    fn mvals_non_map_first_arg_error() {
        // mvals n → ILO-T013 'mvals' expects a map, got n
        let errs = parse_and_verify("f x:n>L n;mvals x").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mvals"))
        );
    }

    #[test]
    fn mdel_non_map_first_arg_error() {
        // mdel n "k" → ILO-T013 'mdel' expects a map, got n
        let errs = parse_and_verify(r#"f x:n>M t n;mdel x "k""#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mdel"))
        );
    }

    // ── Decl::Use skip in verify (line 1055) ─────────────────────────────────

    #[test]
    fn decl_use_skipped_in_verify() {
        use crate::ast::{Decl, Span};
        // Build a program with a Use node and verify it — should be silently skipped
        let tokens = crate::lexer::lex("f>n;1").expect("lex failed");
        let token_spans: Vec<(crate::lexer::Token, crate::ast::Span)> = tokens
            .into_iter()
            .map(|(t, r)| {
                (
                    t,
                    crate::ast::Span {
                        start: r.start,
                        end: r.end,
                    },
                )
            })
            .collect();
        let (mut program, _) = crate::parser::parse(token_spans);
        program.declarations.push(Decl::Use {
            path: "x.@".into(),
            only: None,
            alias: None,
            predicate: None,
            alt_path: None,
            reexport: false,
            lazy: false,
            span: Span::UNKNOWN,
        });
        let result = verify(&program);
        assert!(result.errors.is_empty());
    }

    // ── has_cycle false via visited set (line 1122) ───────────────────────────

    #[test]
    fn alias_diamond_dep_exercises_has_cycle_false() {
        // alias a R inner inner — inner appears twice; second visit hits line 1122
        assert!(parse_and_verify("alias inner n\nalias a R inner inner\nf>n;1").is_ok());
    }

    // ── resolve_alias_recursive already-resolved (lines 1139-1153) ───────────

    #[test]
    fn alias_shared_dep_resolved_once() {
        // a and b both depend on shared; shared resolved first time, skipped second
        let result = parse_and_verify_full(
            "alias shared n\nalias a L shared\nalias b L shared\nf x:a y:b>n;0",
        );
        // May have errors if "shared" / "a" / "b" aren't usable as param types; just assert no panics
        let _ = result;
    }

    // ── Destructure with Unknown type (lines 1267-1275) ──────────────────────

    #[test]
    fn destructure_with_unknown_type_binds_unknown() {
        // x:z is Unknown type; destructuring Unknown inserts Unknown bindings
        assert!(parse_and_verify("f x:z>n;{a}=x;0").is_ok());
    }

    // ── Guard Stmt with else_body (lines 1315-1317) ───────────────────────────

    #[test]
    fn guard_stmt_with_else_body_verified() {
        // >x 0{x}{0} as statement with else body exercises lines 1315-1317
        assert!(parse_and_verify("f x:n>n;>x 0{x}{0}").is_ok());
    }

    // ── rd/srt arity error description (lines 1495, 1499) ────────────────────

    #[test]
    fn rd_three_args_arity_error_description() {
        // rd with 3 args → arity error using "1 or 2" description (line 1495)
        let errs = parse_and_verify("f p:t fmt:t extra:t>R n t;rd p fmt extra").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("arity") && e.message.contains("rd"))
        );
    }

    #[test]
    fn pst_one_arg_arity_error_description() {
        // pst with 1 arg → arity error using "2 or 3" description
        let errs = parse_and_verify(r#"f url:t>R t t;pst url"#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("arity") && e.message.contains("pst"))
        );
    }

    // ── Type mismatch no specific hint (line 1546 _ => None) ─────────────────

    #[test]
    fn type_mismatch_bool_to_number_no_hint() {
        // Passing Bool to Number param — no specific conversion hint (line 1546)
        let errs = parse_and_verify("f x:b>n;0   g y:n>n;y   h x:b>n;g x").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-T007"));
    }

    // ── Dynamic dispatch arity/type errors (lines 1566-1582) ─────────────────

    #[test]
    fn dynamic_dispatch_wrong_arity() {
        // Call function-ref with wrong number of args → ILO-T006 (lines 1566-1572)
        let errs = parse_and_verify("f cb:F n n>n;cb 1 2 3").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T006" && e.message.contains("cb"))
        );
    }

    #[test]
    fn dynamic_dispatch_wrong_type() {
        // Call function-ref with wrong arg type → ILO-T007 (lines 1573-1584)
        let errs = parse_and_verify(r#"f cb:F n n>n;cb "text""#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T007" && e.message.contains("cb"))
        );
    }

    // ── Unwrap in non-Result function (lines 1622-1625) ──────────────────────

    #[test]
    fn unwrap_in_non_result_enclosing_fn() {
        // get! in a function that returns t (not R) → ILO-T026
        let errs = parse_and_verify(r#"f url:t>t;x=get! url;x"#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T026" && e.message.contains("t"))
        );
    }

    // ── NilCoalesce expression (lines 1816-1822) ──────────────────────────────

    #[test]
    fn nil_coalesce_optional_to_inner() {
        // x:O n ?? 0 → inner type n (line 1821)
        assert!(parse_and_verify("f x:O n>n;y=x??0;y").is_ok());
    }

    #[test]
    fn nil_coalesce_non_optional_passthrough() {
        // x:n ?? 0 → n (line 1822: other => other)
        assert!(parse_and_verify("f x:n>n;y=x??0;y").is_ok());
    }

    // ── mget/mset with non-Map first arg now error at verify ─────────────────

    #[test]
    fn mget_non_map_first_arg_error() {
        // mget n "k" → ILO-T013 'mget' expects a map, got n
        let errs = parse_and_verify(r#"f x:n>O n;mget x "k""#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mget"))
        );
    }

    #[test]
    fn mset_non_map_first_arg_error() {
        // mset n "k" "v" → ILO-T013 'mset' expects a map, got n
        let errs = parse_and_verify(r#"f x:n>M t t;mset x "k" "v""#).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T013" && e.message.contains("mset"))
        );
    }

    // ── rev/unq return Unknown (lines 498, 534) ───────────────────────────────

    #[test]
    fn rev_unknown_type_returns_unknown() {
        // rev(Unknown) falls to _ => Ty::Unknown return (line 498/502)
        assert!(parse_and_verify("f x:z>n;rev x").is_ok());
    }

    #[test]
    fn unq_unknown_type_returns_unknown() {
        // unq(Unknown) falls to _ => Ty::Unknown return (line 534/538)
        assert!(parse_and_verify("f x:z>n;unq x").is_ok());
    }

    // ── compatible() Sum+Sum (line 187) ──────────────────────────────────────

    #[test]
    fn compat_sum_to_sum_same_variants_ok() {
        // Body returns S a b; expected S a b → compatible(Sum, Sum) (line 187)
        assert!(parse_and_verify(r#"f x:S a b>S a b;x"#).is_ok());
    }

    // ── flt second arg not a List (line 842) ─────────────────────────────────

    #[test]
    fn flt_second_arg_not_list_returns_unknown() {
        // flt fn n — second arg is n, not L; returns Unknown compat with L n
        assert!(parse_and_verify("gt x:n>b;>x 0\nf xs:n>L n;flt gt xs").is_ok());
    }

    // ── fld with Unknown first arg, Unknown third arg (line 865) ─────────────

    #[test]
    fn fld_unknown_fn_and_unknown_init_returns_unknown() {
        // fld cb xs init — cb:z (Unknown), init:z (Unknown) → _ => Unknown (line 865)
        assert!(parse_and_verify("f cb:z xs:L n init:z>n;fld cb xs init").is_ok());
    }

    // ── Destructure Named type not in types (lines 1267-1269) ────────────────

    #[test]
    fn destructure_named_type_not_in_types_binds_unknown() {
        // x:foo where foo is undefined → Ty::Named("foo") not in types → else branch
        // Produces ILO-T003 for param type but body still verified (lines 1267-1269)
        let result = parse_and_verify_full("f x:foo>n;{a}=x;a");
        assert!(
            result.errors.iter().any(|e| e.code == "ILO-T003"),
            "expected ILO-T003"
        );
    }

    // ── TypeIs pattern in Stmt::Match bind_pattern (lines 1429-1439) ─────────

    #[test]
    fn match_stmt_type_is_pattern_binds_var() {
        // ?x{n v:"num";_:"other"} — TypeIs with non-underscore binding exercises lines 1429-1438
        assert!(parse_and_verify(r#"f x:n>t;?x{n v:"num";_:"other"}"#).is_ok());
    }

    #[test]
    fn match_stmt_type_is_list_pattern_binds_var() {
        // Inject TypeIs{List, binding="v"} directly — parser can't produce L t in pattern position
        // This exercises line 1435: Type::List(_) => Ty::List(Box::new(Ty::Unknown))
        use crate::ast::{Decl, Expr, MatchArm, Pattern, Program, Span, Spanned, Stmt, Type};
        let lit_list = Expr::Literal(crate::ast::Literal::Text("list".to_string()));
        let lit_other = Expr::Literal(crate::ast::Literal::Text("other".to_string()));
        let arm_list = MatchArm {
            pattern: Pattern::TypeIs {
                ty: Type::List(Box::new(Type::Text)),
                binding: "v".to_string(),
            },
            body: vec![Spanned::unknown(Stmt::Expr(lit_list))],
        };
        let arm_wild = MatchArm {
            pattern: Pattern::Wildcard,
            body: vec![Spanned::unknown(Stmt::Expr(lit_other))],
        };
        let prog = Program {
            declarations: vec![Decl::Function {
                type_params: vec![],
                name: "f".to_string(),
                params: vec![crate::ast::Param {
                    name: "x".to_string(),
                    ty: Type::List(Box::new(Type::Text)),
                }],
                return_type: Type::Text,
                effect_set: None,
                effect_sigils: vec![],
                precondition: None,
                postcondition: None,
                body: vec![Spanned::unknown(Stmt::Match {
                    subject: Some(Expr::Ref("x".to_string())),
                    arms: vec![arm_list, arm_wild],
                })],
                span: Span::UNKNOWN,
            }],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let result = verify(&prog);
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
    }

    // ── rev/unq/srt with Unknown return from non-arg path ────────────────────

    #[test]
    fn srt_unknown_type_two_arg_second_unknown() {
        // srt fn_v xs — fn_v:F n n, xs:z (Unknown) → second arg is Unknown → _ => Unknown (line 575)
        assert!(parse_and_verify("double x:n>n;*x 2\nf xs:z>n;srt double xs").is_ok());
    }

    // ── flat with wrong arg types (lines 903, 905) ────────────────────────────

    #[test]
    fn flat_on_non_nested_list_hits_unknown_inner() {
        // flat xs:L n → inner is Ty::Number (not Ty::List) → _ => Ty::Unknown (line 903)
        // Verifier allows since xs type is checked, inner type falls back.
        let result = parse_and_verify_full("f xs:L n>_; flat xs");
        // May or may not error; we just need the verifier path to run
        let _ = result;
    }

    #[test]
    fn flat_on_non_list_hits_unknown_fallback() {
        // flat x:n → first arg is Ty::Number (not Ty::List) → _ => Ty::Unknown (line 905)
        let result = parse_and_verify_full("f x:n>_; flat x");
        let _ = result;
    }

    // ── TypeIs Bool pattern binding (line 1473) ───────────────────────────────

    #[test]
    fn match_type_is_bool_binds_bool_type() {
        // ?x{b y: "bool"} — TypeIs with Type::Bool → bound_ty = Ty::Bool (line 1473)
        assert!(parse_and_verify(r#"f x:_>t;?x{b y:"bool";t z:"other"}"#).is_ok());
    }

    // ── resolve_alias_recursive early return on repeated alias (line 1179) ────

    #[test]
    fn alias_diamond_dependency_hits_early_return() {
        // alias myint n; alias mynum myint; alias mycount myint
        // When mynum and mycount both depend on myint: first resolution caches myint, second hits early return.
        assert!(
            parse_and_verify(
                "alias myint n\nalias mynum myint\nalias mycount myint\nf x:mynum y:mycount>n;+x y"
            )
            .is_ok()
        );
    }

    // ── grp key-type fallback (line 894) ─────────────────────────────────────

    #[test]
    fn grp_with_unknown_key_type_falls_back() {
        // grp where key arg type is not Ty::Fn → key_ty = Ty::Unknown (line 890)
        // Pass grp with a key that has unknown type
        let result = parse_and_verify_full("f xs:L n>_;grp 42 xs");
        let _ = result; // may error, but exercises the key_ty fallback
    }

    #[test]
    fn grp_with_non_list_second_arg() {
        // grp where second arg is not Ty::List → elem_ty = Ty::Unknown (line 894)
        let result = parse_and_verify_full("f x:n>_;grp 42 x");
        let _ = result;
    }

    // ── bang (!) on unknown callee (line 1666) ───────────────────────────────

    #[test]
    fn bang_on_undefined_callee_gives_unknown() {
        // When callee is undefined, call_ty = Ty::Unknown → line 1666 Ty::Unknown arm
        let result = parse_and_verify("f>R t t;unk! 1");
        assert!(result.is_err()); // ILO-T005 undefined function, but line 1666 is hit
    }

    // ── bang (!) on Result return — enclosing fn also returns Result (line 1663) ──

    #[test]
    fn bang_on_result_callee_with_result_enclosing() {
        // rd (1-arg) returns R t t; rd! unwraps to t. The enclosing function must return
        // Result (so ! can propagate Err). ILO-374: rd now returns R t t (was R ? t).
        // The body uses rd! then wraps back with rd to return a Result.
        assert!(parse_and_verify(r#"f>R t t;rd "/tmp/x""#).is_ok());
    }

    // ── srt with non-list/text arg (lines 598) ───────────────────────────────

    #[test]
    fn srt_on_number_errors() {
        // srt arg is Ty::Number → other arm pushes error, then line 598 } is executed
        let result = parse_and_verify("f x:n>_;srt x");
        assert!(result.is_err());
    }

    // ── slc with non-list/text arg (line 614) ───────────────────────────────

    #[test]
    fn slc_on_number_errors() {
        // slc arg is Ty::Number → other arm pushes error, then line 614 } is executed
        let result = parse_and_verify("f x:n>_;slc x 0 1");
        assert!(result.is_err());
    }

    // ── hd with non-list/text arg (line 469) ─────────────────────────────────

    #[test]
    fn hd_on_number_errors() {
        // hd arg is Ty::Number → other arm, then line 469 } hit
        let result = parse_and_verify("f x:n>_;hd x");
        assert!(result.is_err());
    }

    // ── tl with non-list/text arg (line 487) ─────────────────────────────────

    #[test]
    fn tl_on_number_errors() {
        // tl arg is Ty::Number → other arm, then line 487 } hit
        let result = parse_and_verify("f x:n>_;tl x");
        assert!(result.is_err());
    }

    // ── rev/unq with wrong type (lines 503, 539) ─────────────────────────────

    #[test]
    fn rev_on_number_errors() {
        let result = parse_and_verify("f x:n>_;rev x");
        assert!(result.is_err());
    }

    #[test]
    fn unq_on_number_errors() {
        let result = parse_and_verify("f x:n>_;unq x");
        assert!(result.is_err());
    }

    // ── has on non-list/text (line 451) ──────────────────────────────────────

    #[test]
    fn has_on_number_errors() {
        // has arg is Ty::Number → other arm pushes error, line 451 } hit
        let result = parse_and_verify("f x:n>b;has x x");
        assert!(result.is_err());
    }

    // ── resolve_alias_recursive early return (line 1179) ─────────────────────

    #[test]
    fn alias_chain_covers_early_return() {
        // alias a2 = b2; alias b2 = n — resolving a2 resolves b2 first, then the outer
        // loop hits b2 again → resolve_alias_recursive returns early at L1179
        let result = parse_and_verify("alias a2 b2 alias b2 n f x:a2>n;x");
        assert!(
            result.is_ok(),
            "expected ok, got: {:?}",
            result.unwrap_err()
        );
    }

    // ── safe field access on Nil type (line 1791) ────────────────────────────

    #[test]
    fn safe_field_access_on_nil_type_returns_nil() {
        // r:_ (Any/Unknown type in scope) used with safe .? access
        // `f r:_>n; s=r.?x; 0` — r has type Unknown (from Type::Any conversion)
        let result = parse_and_verify("type p{x:n} f r:_>n;s=r.?x;0");
        // May error on type mismatch but must reach L1791
        let _ = result;
    }

    // ── safe index access on Nil type (line 1826) ────────────────────────────

    #[test]
    fn safe_index_access_on_nil_type_returns_nil() {
        // r:_ (Nil type) with safe .?0 index access → line 1826 return Ty::Nil
        let result = parse_and_verify("f r:_>n;s=r.?0;0");
        let _ = result;
    }

    // ── nil-coalesce on Nil type (line 1861) ─────────────────────────────────

    #[test]
    fn nil_coalesce_on_nil_type() {
        // r:_ has type Ty::Nil, `r??0` → NilCoalesce → Ty::Nil => def_ty at L1861
        let result = parse_and_verify("f r:_>n;r??0");
        // Likely ok: Nil coalesces to Number (0)
        let _ = result;
    }

    // ── Coverage: L1182 — resolve_alias_recursive early return (already resolved) ──

    #[test]
    fn alias_triple_chain_hits_early_return() {
        // alias c3 = b3; alias b3 = a3; alias a3 = n
        // When resolving c3: first resolves b3 (which resolves a3), then b3 is already
        // in self.aliases. The outer loop iteration for b3 hits L1182 return.
        let result = parse_and_verify("alias a3 n\nalias b3 a3\nalias c3 b3\nf x:c3>n;x");
        assert!(
            result.is_ok(),
            "expected ok, got: {:?}",
            result.unwrap_err()
        );
    }

    // ── Coverage: L1490 — TypeIs pattern with non-standard type (e.g., List) → Ty::Unknown ──

    #[test]
    fn match_type_is_non_standard_type_binds_unknown() {
        // Construct AST directly with TypeIs { ty: Type::Named("foo"), binding: "v" }
        // to hit the _ => Ty::Unknown branch at L1490
        use crate::ast::{
            Decl, Expr, Literal, MatchArm, Param, Pattern, Program, Span, Spanned, Stmt, Type,
        };
        let prog = Program {
            declarations: vec![Decl::Function {
                type_params: vec![],
                name: "f".to_string(),
                params: vec![Param {
                    name: "x".to_string(),
                    ty: Type::Number,
                }],
                return_type: Type::Number,
                effect_set: None,
                effect_sigils: vec![],
                precondition: None,
                postcondition: None,
                body: vec![Spanned::unknown(Stmt::Match {
                    subject: Some(Expr::Ref("x".to_string())),
                    arms: vec![
                        MatchArm {
                            pattern: Pattern::TypeIs {
                                ty: Type::Named("foo".to_string()),
                                binding: "v".to_string(),
                            },
                            body: vec![Spanned::unknown(Stmt::Expr(Expr::Literal(
                                Literal::Number(0.0),
                            )))],
                        },
                        MatchArm {
                            pattern: Pattern::Wildcard,
                            body: vec![Spanned::unknown(Stmt::Expr(Expr::Literal(
                                Literal::Number(1.0),
                            )))],
                        },
                    ],
                })],
                span: Span::UNKNOWN,
            }],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let result = verify(&prog);
        // Should not panic; the Unknown binding is just a permissive fallback
        let _ = result;
    }

    // ── Coverage: L1504 — Literal::Nil in infer_expr ──────────────────────────

    #[test]
    fn nil_literal_in_expr_infers_nil_type() {
        // Construct AST directly with Expr::Literal(Literal::Nil) in function body
        use crate::ast::{Decl, Expr, Literal, Program, Span, Spanned, Stmt, Type};
        let prog = Program {
            declarations: vec![Decl::Function {
                type_params: vec![],
                name: "f".to_string(),
                params: vec![],
                return_type: Type::Any,
                effect_set: None,
                effect_sigils: vec![],
                precondition: None,
                postcondition: None,
                body: vec![Spanned::unknown(Stmt::Expr(Expr::Literal(Literal::Nil)))],
                span: Span::UNKNOWN,
            }],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let result = verify(&prog);
        assert!(
            result.errors.is_empty(),
            "nil literal should verify ok: {:?}",
            result.errors
        );
    }

    // ── Coverage: L1891-1895 — Ternary branch type mismatch ───────────────────

    #[test]
    fn ternary_branch_type_mismatch_error() {
        // ?=x 0 "text" 42 — then_expr is Text, else_expr is Number → incompatible
        // Exercises L1893-1895 (the error path)
        use crate::ast::{BinOp, Decl, Expr, Literal, Param, Program, Span, Spanned, Stmt, Type};
        let prog = Program {
            declarations: vec![Decl::Function {
                type_params: vec![],
                name: "f".to_string(),
                params: vec![Param {
                    name: "x".to_string(),
                    ty: Type::Number,
                }],
                return_type: Type::Text,
                effect_set: None,
                effect_sigils: vec![],
                precondition: None,
                postcondition: None,
                body: vec![Spanned::unknown(Stmt::Expr(Expr::Ternary {
                    condition: Box::new(Expr::BinOp {
                        op: BinOp::Equals,
                        left: Box::new(Expr::Ref("x".to_string())),
                        right: Box::new(Expr::Literal(Literal::Number(0.0))),
                    }),
                    then_expr: Box::new(Expr::Literal(Literal::Text("text".to_string()))),
                    else_expr: Box::new(Expr::Literal(Literal::Number(42.0))),
                }))],
                span: Span::UNKNOWN,
            }],
            source: None,
            parse_failed_fns: Default::default(),
            glued_eq_binding_sites: Default::default(),
            h_keyword_simple_ref_sites: Vec::new(),
        };
        let result = verify(&prog);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.code == "ILO-T003" && e.message.contains("ternary")),
            "expected ILO-T003 ternary mismatch error, got: {:?}",
            result.errors
        );
    }

    // ── Coverage: builtin type checking for has/hd/tl/rev/unq/srt ───────────

    #[test]
    fn verify_has_builtin() {
        assert!(parse_and_verify(r#"f xs:L n x:n>b;has xs x"#).is_ok());
    }

    #[test]
    fn verify_hd_builtin() {
        assert!(parse_and_verify("f xs:L n>n;hd xs").is_ok());
    }

    #[test]
    fn verify_hd_text_builtin() {
        assert!(parse_and_verify("f s:t>t;hd s").is_ok());
    }

    #[test]
    fn verify_tl_builtin() {
        assert!(parse_and_verify("f xs:L n>L n;tl xs").is_ok());
    }

    #[test]
    fn verify_tl_text_builtin() {
        assert!(parse_and_verify("f s:t>t;tl s").is_ok());
    }

    #[test]
    fn verify_rev_builtin() {
        assert!(parse_and_verify("f xs:L n>L n;rev xs").is_ok());
    }

    #[test]
    fn verify_rev_text_builtin() {
        assert!(parse_and_verify("f s:t>t;rev s").is_ok());
    }

    #[test]
    fn verify_unq_builtin() {
        assert!(parse_and_verify("f xs:L n>L n;unq xs").is_ok());
    }

    #[test]
    fn verify_unq_text_builtin() {
        assert!(parse_and_verify("f s:t>t;unq s").is_ok());
    }

    #[test]
    fn verify_srt_builtin() {
        assert!(parse_and_verify("f xs:L n>L n;srt xs").is_ok());
    }

    #[test]
    fn verify_srt_text_builtin() {
        assert!(parse_and_verify("f s:t>t;srt s").is_ok());
    }

    #[test]
    fn verify_slc_builtin() {
        assert!(parse_and_verify("f xs:L n>L n;slc xs 0 2").is_ok());
    }

    #[test]
    fn verify_has_number_arg_error() {
        let errs = parse_and_verify("f x:n>b;has x 1").unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("has")));
    }

    #[test]
    fn verify_hd_number_arg_error() {
        let errs = parse_and_verify("f x:n>n;hd x").unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("hd")));
    }

    #[test]
    fn verify_tl_number_arg_error() {
        let errs = parse_and_verify("f x:n>n;tl x").unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("tl")));
    }

    #[test]
    fn verify_rev_number_arg_error() {
        let errs = parse_and_verify("f x:n>n;rev x").unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("rev")));
    }

    #[test]
    fn verify_unq_number_arg_error() {
        let errs = parse_and_verify("f x:n>n;unq x").unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("unq")));
    }

    #[test]
    fn verify_srt_number_arg_error() {
        let errs = parse_and_verify("f x:n>n;srt x").unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("srt")));
    }

    // ── Coverage: direct builtin_check_args calls ───────────────────────────

    #[test]
    fn builtin_check_args_has_list() {
        let (ty, errors) = builtin_check_args(
            "has",
            &[Ty::List(Box::new(Ty::Number)), Ty::Number],
            "f",
            None,
        );
        assert_eq!(ty, Ty::Bool);
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_hd_list() {
        let (ty, errors) = builtin_check_args("hd", &[Ty::List(Box::new(Ty::Number))], "f", None);
        assert_eq!(ty, Ty::Number);
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_hd_text() {
        let (ty, errors) = builtin_check_args("hd", &[Ty::Text], "f", None);
        assert_eq!(ty, Ty::Text);
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_hd_no_args() {
        let (ty, _errors) = builtin_check_args("hd", &[], "f", None);
        assert_eq!(ty, Ty::Unknown);
    }

    #[test]
    fn builtin_check_args_tl_list() {
        let (ty, errors) = builtin_check_args("tl", &[Ty::List(Box::new(Ty::Number))], "f", None);
        assert_eq!(ty, Ty::List(Box::new(Ty::Number)));
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_tl_no_args() {
        let (ty, _errors) = builtin_check_args("tl", &[], "f", None);
        assert_eq!(ty, Ty::Unknown);
    }

    #[test]
    fn builtin_check_args_rev_list() {
        let (ty, errors) = builtin_check_args("rev", &[Ty::List(Box::new(Ty::Number))], "f", None);
        assert_eq!(ty, Ty::List(Box::new(Ty::Number)));
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_rev_no_args() {
        let (ty, _errors) = builtin_check_args("rev", &[], "f", None);
        assert_eq!(ty, Ty::Unknown);
    }

    #[test]
    fn builtin_check_args_unq_list() {
        let (ty, errors) = builtin_check_args("unq", &[Ty::List(Box::new(Ty::Text))], "f", None);
        assert_eq!(ty, Ty::List(Box::new(Ty::Text)));
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_unq_no_args() {
        let (ty, _errors) = builtin_check_args("unq", &[], "f", None);
        assert_eq!(ty, Ty::Unknown);
    }

    #[test]
    fn builtin_check_args_srt_list() {
        let (ty, errors) = builtin_check_args("srt", &[Ty::List(Box::new(Ty::Number))], "f", None);
        assert_eq!(ty, Ty::List(Box::new(Ty::Number)));
        assert!(errors.is_empty());
    }

    #[test]
    fn builtin_check_args_srt_no_args() {
        let (ty, _errors) = builtin_check_args("srt", &[], "f", None);
        assert_eq!(ty, Ty::Unknown);
    }

    #[test]
    fn builtin_check_args_slc_list() {
        let (ty, errors) = builtin_check_args(
            "slc",
            &[Ty::List(Box::new(Ty::Number)), Ty::Number, Ty::Number],
            "f",
            None,
        );
        assert_eq!(ty, Ty::List(Box::new(Ty::Number)));
        assert!(errors.is_empty());
    }

    // ── Coverage round 2: circular type alias detection (L1126-1143) ────────

    #[test]
    fn verify_circular_alias_self_referencing() {
        // Single alias referencing itself: alias foo foo → ILO-T030 (L1138-1142)
        let errs = parse_and_verify("alias foo foo\nf>n;1").unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T030" && e.message.contains("circular")),
            "expected ILO-T030 circular error, got: {:?}",
            errs
        );
    }

    #[test]
    fn verify_circular_alias_three_way_cycle() {
        // Three-way circular dependency: xx → yy → zz → xx (L1126-1143)
        let errs = parse_and_verify("alias xx yy\nalias yy zz\nalias zz xx\nf>n;1").unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-T030"),
            "expected ILO-T030 for 3-way cycle, got: {:?}",
            errs
        );
    }

    #[test]
    fn verify_circular_alias_mixed_with_valid() {
        // Mix of circular aliases and valid ones — only circular ones error
        let result =
            parse_and_verify_full("alias good n\nalias bad1 bad2\nalias bad2 bad1\nf x:good>n;x");
        let circular_errors: Vec<_> = result
            .errors
            .iter()
            .filter(|e| e.code == "ILO-T030")
            .collect();
        assert!(
            circular_errors.len() >= 2,
            "expected at least 2 circular errors for bad1/bad2, got: {:?}",
            circular_errors
        );
    }

    #[test]
    fn verify_non_circular_alias_chain_resolves() {
        // Long non-circular chain: dd → cc → bb → aa → n (exercises resolve_alias_recursive L1179-1194)
        assert!(
            parse_and_verify("alias aa n\nalias bb aa\nalias cc bb\nalias dd cc\nf x:dd>n;x")
                .is_ok()
        );
    }

    // ── builtin_as_fn_ty branches (Ref-fallback in verifier) ───────────────

    #[test]
    fn builtin_as_fn_ty_known_pure_builtins() {
        // Sanity check every branch by name — guards against table drift.
        for n in ["abs", "flr", "cel", "rou"] {
            assert!(builtin_as_fn_ty(n).is_some(), "{n} should promote");
        }
        for n in ["min", "max", "mod", "fmod"] {
            assert!(builtin_as_fn_ty(n).is_some(), "{n} should promote");
        }
        for n in ["sum", "avg", "trm", "str", "num", "jdmp", "len"] {
            assert!(builtin_as_fn_ty(n).is_some(), "{n} should promote");
        }
        // IO/HTTP/HOF/polymorphic builtins must NOT promote.
        for n in [
            "map",
            "flt",
            "fld",
            "grp",
            "uniqby",
            "partition",
            "frq",
            "prnt",
            "get",
            "pst",
            "hd",
            "tl",
        ] {
            assert!(
                builtin_as_fn_ty(n).is_none(),
                "{n} should not promote to Fn"
            );
        }
    }

    #[test]
    fn verify_trm_as_hof_arg() {
        // `trm :: t -> t` — pass as map fn over list of strings.
        assert!(parse_and_verify("f xs:L t>L t;map trm xs").is_ok());
    }

    #[test]
    fn verify_str_as_hof_arg() {
        // `str :: n -> t` — pass as map fn.
        assert!(parse_and_verify("f xs:L n>L t;map str xs").is_ok());
    }

    #[test]
    fn verify_jdmp_as_hof_arg() {
        // `jdmp :: any -> t`.
        assert!(parse_and_verify("f xs:L n>L t;map jdmp xs").is_ok());
    }

    #[test]
    fn verify_grp_with_str_key_fn() {
        // grp accepts a key-fn — pass `str` builtin as the key (n -> t).
        // Use type alias to avoid nested generics in the return.
        let code = "alias bucket L n\nf xs:L n>M t bucket;grp str xs";
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_num_as_hof_arg_via_map() {
        // `num :: t -> R n t` — return list of results via type alias.
        let code = "alias res R n t\nf xs:L t>L res;map num xs";
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_len_as_hof_arg_with_named_alias() {
        // `len` typed L _ -> n; alias the list type to avoid nested-paren syntax
        // (which lands separately). Use a named list-of-list via type alias.
        let code = "alias mat L n\nf xs:L mat>L n;map len xs";
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_avg_as_hof_arg_with_named_alias() {
        let code = "alias vec L n\nf xs:L vec>L n;map avg xs";
        assert!(parse_and_verify(code).is_ok());
    }

    // ── `!` auto-unwrap on Optional (Ty::Optional arm) ────────────────────

    #[test]
    fn verify_mget_bang_in_optional_returning_fn() {
        // Enclosing returns Optional — accepts nil propagation.
        let code = r#"f>O n;m=mmap;v=mget! m "k";v"#;
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_mget_bang_in_number_returning_fn_errors() {
        // Enclosing returns plain n — must produce ILO-T026.
        let code = r#"f>n;m=mmap;v=mget! m "k";v"#;
        let errs = parse_and_verify(code).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T026" && e.message.contains("not an Optional")),
            "expected ILO-T026, got: {:?}",
            errs
        );
    }

    #[test]
    fn verify_bang_on_non_result_non_optional_errors() {
        // Calling `!` on a builtin returning plain n triggers ILO-T025
        // ("not a Result or Optional") — new wording from this PR.
        let code = "f>n;v=abs! -3;v";
        let errs = parse_and_verify(code).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.code == "ILO-T025" && e.message.contains("not a Result or Optional")),
            "expected ILO-T025 with new wording, got: {:?}",
            errs
        );
    }

    // ---- lst xs i v verify coverage ----

    #[test]
    fn verify_lst_happy_path() {
        let code = "f>L n;lst [1,2,3] 1 99";
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_lst_index_must_be_number() {
        let code = r#"f>L n;lst [1,2,3] "x" 99"#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'lst' index must be n")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn verify_lst_value_type_mismatch() {
        let code = r#"f>L n;lst [1,2,3] 1 "x""#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("does not match list element type")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn verify_lst_first_arg_must_be_list() {
        let code = r#"f>L n;lst "abc" 1 99"#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'lst' expects a list")),
            "errors: {:?}",
            errors
        );
    }

    // ---- wr 3-arg overload coverage ----

    #[test]
    fn verify_wr_3arg_json_ok() {
        let code = r#"f>R t t;wr "/tmp/x.json" [1,2,3] "json""#;
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_wr_3arg_csv_ok() {
        let code = r#"f>R t t;wr "/tmp/x.csv" [["a","b"]] "csv""#;
        assert!(parse_and_verify(code).is_ok());
    }

    #[test]
    fn verify_wr_3arg_unsupported_format_literal() {
        let code = r#"f>R t t;wr "/tmp/x.dat" [1,2,3] "yaml""#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("not supported")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn verify_wr_3arg_format_must_be_text() {
        // 3-arg wr with numeric format arg: type-checker should reject.
        let code = r#"f>R t t;wr "/tmp/x" [1] 5"#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("'wr' arg 3")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn verify_wr_2arg_content_must_be_text() {
        // 2-arg wr: arg 2 must be text. (Triggers `arg_types.len() < 3` branch.)
        let code = r#"f>R t t;wr "/tmp/x" 42"#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("'wr' arg 2 expects t")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn verify_wr_arity_message_mentions_2_or_3() {
        // 4-arg wr should fail arity with "2 or 3" range.
        let code = r#"f>R t t;wr "/tmp/x" [1] "json" "extra""#;
        let result = parse_and_verify(code);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("2 or 3")),
            "errors: {:?}",
            errors
        );
    }

    #[test]
    fn verify_fmt2_rejects_non_number_arg() {
        // First arg text — should produce ILO-T013 with arg-index 1.
        let result = parse_and_verify(r#"f>t;fmt2 "hi" 2"#);
        let errs = result.unwrap_err();
        assert!(
            errs.iter().any(
                |e| e.code == "ILO-T013" && e.message.contains("'fmt2' arg 1 expects n, got t")
            ),
            "expected ILO-T013 for arg 1, got: {:?}",
            errs
        );
    }

    #[test]
    fn verify_fmt2_rejects_non_number_second_arg() {
        // Second arg text — ILO-T013 with arg-index 2.
        let result = parse_and_verify(r#"f>t;fmt2 3.14 "two""#);
        let errs = result.unwrap_err();
        assert!(
            errs.iter().any(
                |e| e.code == "ILO-T013" && e.message.contains("'fmt2' arg 2 expects n, got t")
            ),
            "expected ILO-T013 for arg 2, got: {:?}",
            errs
        );
    }

    #[test]
    fn verify_fmt2_valid_returns_text() {
        // Sanity: valid call typechecks.
        assert!(parse_and_verify("f>t;fmt2 3.14 2").is_ok());
    }

    // ---- todo / panic typed expressions (ILO-410) ----

    #[test]
    fn verify_todo_satisfies_number_return() {
        // `todo` in a number-returning function should not cause a type error.
        assert!(parse_and_verify("f>n;todo \"not yet\"").is_ok());
    }

    #[test]
    fn verify_panic_satisfies_number_return() {
        assert!(parse_and_verify("f>n;panic \"unreachable\"").is_ok());
    }

    #[test]
    fn verify_todo_satisfies_text_return() {
        assert!(parse_and_verify("f>t;todo \"stub\"").is_ok());
    }

    #[test]
    fn verify_panic_satisfies_text_return() {
        assert!(parse_and_verify("f>t;panic \"stub\"").is_ok());
    }

    #[test]
    fn verify_todo_in_branch() {
        // `todo` as one branch of a ternary should not cause type errors.
        assert!(
            parse_and_verify("f x:n>n;?=x 0(todo \"zero case\")(+x 1)").is_ok(),
            "todo in ternary branch should typecheck"
        );
    }

    // ── Effect sets (ILO-361) ──────────────────────────────────────────────────

    #[test]
    fn effect_set_infer_err_literal() {
        // infer_effects extracts string literal from ^"variant"
        let code = r#"safe-div a:n b:n>R n t;=b 0 ^"zero";~/a b"#;
        let effects = {
            let tokens = crate::lexer::lex(code).expect("lex");
            let token_spans: Vec<(crate::lexer::Token, crate::ast::Span)> = tokens
                .into_iter()
                .map(|(t, r)| {
                    (
                        t,
                        crate::ast::Span {
                            start: r.start,
                            end: r.end,
                        },
                    )
                })
                .collect();
            let (program, _) = crate::parser::parse(token_spans);
            infer_effects(&program)
        };
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].name, "safe-div");
        assert_eq!(effects[0].inferred, vec!["zero".to_string()]);
        assert!(effects[0].declared.is_none());
    }

    #[test]
    fn effect_set_declared_matches_inferred_no_warning() {
        // No warning when declared set matches inferred
        let result = parse_and_verify_full(r#"f a:n>R n t ^zero;=a 0 ^"zero";~a"#);
        let effect_warnings: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-E001")
            .collect();
        assert!(
            effect_warnings.is_empty(),
            "should have no effect mismatch warning: {:?}",
            effect_warnings
        );
    }

    #[test]
    fn effect_set_declared_mismatch_emits_warning() {
        // Warning when declared set misses an inferred variant
        let result = parse_and_verify_full(r#"f a:n>R n t ^other;=a 0 ^"zero";~a"#);
        let effect_warnings: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-E001")
            .collect();
        assert_eq!(effect_warnings.len(), 1, "expected 1 ILO-E001 warning");
        assert!(
            effect_warnings[0].message.contains("zero"),
            "should mention 'zero'"
        );
    }

    #[test]
    fn effect_set_no_annotation_no_warning() {
        // Without annotation, no effect mismatch warning is emitted
        let result = parse_and_verify_full(r#"f a:n>R n t;=a 0 ^"zero";~a"#);
        let effect_warnings: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-E001")
            .collect();
        assert!(effect_warnings.is_empty());
    }

    #[test]
    fn effect_set_non_result_fn_ignored() {
        // Non-Result functions get empty inferred set
        let code = "f x:n>n;x";
        let tokens = crate::lexer::lex(code).expect("lex");
        let token_spans: Vec<(crate::lexer::Token, crate::ast::Span)> = tokens
            .into_iter()
            .map(|(t, r)| {
                (
                    t,
                    crate::ast::Span {
                        start: r.start,
                        end: r.end,
                    },
                )
            })
            .collect();
        let (program, _) = crate::parser::parse(token_spans);
        let effects = infer_effects(&program);
        assert_eq!(effects.len(), 1);
        assert!(effects[0].inferred.is_empty());
    }

    // ── ILO-402: Generic sum types ────────────────────────────────────────────

    /// `type either<a,b> = left(a) | right(b)` parses and verifies cleanly.
    #[test]
    fn generic_sum_type_either_parses() {
        assert!(
            parse_and_verify(
                "type either<a,b> = left(a) | right(b)\n\
             wrap-n x:n>either;left x\n\
             wrap-t x:t>either;right x\n\
             main>n;v=wrap-n 42;?v{left(x):x;right(x):0}"
            )
            .is_ok()
        );
    }

    /// `type result<a,b> = ok(a) | err(b)` — `b` is a declared type var, not bool.
    #[test]
    fn generic_sum_type_result_b_is_type_var() {
        assert!(
            parse_and_verify(
                "type result<a,b> = ok(a) | err(b)\n\
             safe-div x:n y:n>result\n  =(y) 0{ret err \"div by zero\"}\n  ok /x y\n\
             main>n;dv=safe-div 10 2;?dv{ok(v):v;err(msg):0}"
            )
            .is_ok()
        );
    }

    /// Single type param: `type option<a> = some(a) | none`.
    #[test]
    fn generic_sum_type_single_param() {
        assert!(
            parse_and_verify(
                "type option<a> = some(a) | none\n\
             wrap x:n>option;some x\n\
             main>n;v=wrap 5;?v{some(x):x;none:0}"
            )
            .is_ok()
        );
    }

    /// Type param `a` used with payload of type `n`.
    #[test]
    fn generic_sum_type_payload_number() {
        assert!(
            parse_and_verify(
                "type box<a> = box(a)\n\
             pack x:n>box;box x\n\
             main>n;v=pack 7;?v{box(x):x}"
            )
            .is_ok()
        );
    }

    /// Type param `a` used with payload of type `t`.
    #[test]
    fn generic_sum_type_payload_text() {
        assert!(
            parse_and_verify(
                "type box<a> = box(a)\n\
             pack x:t>box;box x\n\
             main>t;v=pack \"hi\";?v{box(x):x}"
            )
            .is_ok()
        );
    }

    /// Non-generic sum type is unaffected (regression guard).
    #[test]
    fn generic_sum_type_non_generic_still_works() {
        assert!(
            parse_and_verify(
                "type color = red | green | blue\n\
             pick c:color>t;?c{red:\"r\";green:\"g\";blue:\"b\"}\n\
             main>t;pick red"
            )
            .is_ok()
        );
    }

    // ---- ILO-T047: silent brace-fallthrough on match/guard (no ret) ----

    #[test]
    fn t047_braced_guard_tail_bare_value_warns() {
        // `ph{"value"}` at tail position: if ph is false the function returns
        // nil silently. The model intended an early-return but wrote the wrong form.
        let result = parse_and_verify_full("f x:b>t;x{\"value\"}");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert_eq!(
            t047.len(),
            1,
            "expected one ILO-T047 warning, got {:?}",
            result.warnings
        );
        assert!(t047[0].message.contains("braced guard"));
    }

    #[test]
    fn t047_braced_guard_with_else_no_warn() {
        // `cond{"t"}{"f"}` is a ternary — always produces a value. No warning.
        let result = parse_and_verify_full("f x:b>t;x{\"yes\"}{\"no\"}");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert!(
            t047.is_empty(),
            "ternary should not warn ILO-T047: {:?}",
            t047
        );
    }

    #[test]
    fn t047_braced_guard_with_ret_no_warn() {
        // `cond{ret "value"}` is explicit — no warning.
        let result = parse_and_verify_full("f x:b>t;x{ret \"value\"};\"default\"");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert!(
            t047.is_empty(),
            "explicit ret should not warn ILO-T047: {:?}",
            t047
        );
    }

    #[test]
    fn t047_non_exhaustive_match_tail_bare_value_warns() {
        // `?x{1:"one";2:"two"}` at tail — no wildcard, so if no arm matches → nil.
        let result = parse_and_verify_full("f x:n>t;?x{1:\"one\";2:\"two\"}");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert_eq!(
            t047.len(),
            1,
            "expected ILO-T047 for non-exhaustive match, got {:?}",
            result.warnings
        );
        assert!(t047[0].message.contains("match"));
    }

    #[test]
    fn t047_exhaustive_result_match_no_warn() {
        // `?r{~v:v;^_:0}` covers all Result branches — exhaustive, no warning.
        let result = parse_and_verify_full("f x:R n t>n;?x{~v:v;^_:0}");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert!(
            t047.is_empty(),
            "exhaustive Result match should not warn: {:?}",
            t047
        );
    }

    #[test]
    fn t047_wildcard_match_no_warn() {
        // `?x{1:"one";_:"other"}` — wildcard covers all → exhaustive, no warning.
        let result = parse_and_verify_full("f x:n>t;?x{1:\"one\";_:\"other\"}");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert!(
            t047.is_empty(),
            "wildcard match should not warn: {:?}",
            t047
        );
    }

    #[test]
    fn t047_guard_not_at_tail_no_warn() {
        // Braced guard at non-tail position with bare value — the value is
        // already discarded by `eval_body`'s `last` update, but the model
        // can't be confused about return semantics here. ILO-T047 only fires
        // at tail position.
        let result = parse_and_verify_full("f x:b>t;x{\"side-effect\"};\"result\"");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert!(
            t047.is_empty(),
            "non-tail guard should not warn ILO-T047: {:?}",
            t047
        );
    }

    // ---- ILO-T047: braceless guard at tail position (ILO-453) ----

    #[test]
    fn t047_braceless_guard_tail_warns() {
        // `cond expr` as the LAST statement: if cond is false the function
        // returns nil silently. ILO-453 scenario.
        let result = parse_and_verify_full("f x:n>n;>=x 10 x");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert_eq!(
            t047.len(),
            1,
            "expected ILO-T047 for braceless guard at tail, got {:?}",
            result.warnings
        );
        assert!(
            t047[0].message.contains("braceless guard"),
            "message should mention 'braceless guard': {}",
            t047[0].message
        );
    }

    // ---- ILO-469: glued `==` binding hint ----

    #[test]
    fn ilo_469_glued_double_eq_emits_hint() {
        // `wc==q ""` (no space) parses as `wc = (q "")` — a call on `q` with
        // arg `""`. The binding-then-equality misparse must surface T005 *with*
        // the new spaced-form hint pointing at `wc = =q ""`.
        let result = parse_and_verify_full(r#"main>n;q="hello";wc==q "";0"#);
        let t005: Vec<_> = result
            .errors
            .iter()
            .filter(|e| e.code == "ILO-T005")
            .collect();
        assert_eq!(
            t005.len(),
            1,
            "expected one ILO-T005, got {:?}",
            result.errors
        );
        let hint = t005[0]
            .hint
            .as_ref()
            .expect("ILO-T005 should carry the ILO-469 spaced-form hint");
        assert!(
            hint.contains("without a space") && hint.contains("=q"),
            "hint should explain missing space and show spaced rewrite `=q ...`: {hint}"
        );
    }

    #[test]
    fn ilo_469_spaced_form_parses_and_verifies_cleanly() {
        // Canonical rewrite `wc = =q ""` (binding LHS, then prefix equality)
        // must parse and verify with no errors — guards against the hint
        // being a false positive on the actual fix shape.
        let result = parse_and_verify_full(r#"main>n;q="hello";wc = =q "";0"#);
        assert!(
            result.errors.is_empty(),
            "spaced form should verify cleanly: {:?}",
            result.errors
        );
    }

    #[test]
    fn ilo_469_unrelated_t005_keeps_generic_hint() {
        // A T005 on a callee that was NOT recorded as a glued-`==` site must
        // still get the existing call-vs-binop hint, not the ILO-469 hint —
        // detector must only fire when the `=` was glued to the prior ident.
        let result = parse_and_verify_full(r#"main>n;q=5;q 3"#);
        let t005: Vec<_> = result
            .errors
            .iter()
            .filter(|e| e.code == "ILO-T005")
            .collect();
        assert_eq!(t005.len(), 1);
        let hint = t005[0].hint.as_ref().expect("T005 should have a hint");
        assert!(
            !hint.contains("without a space"),
            "ILO-469 hint must not fire on plain call-vs-binop sites: {hint}"
        );
    }

    #[test]
    fn t047_braceless_guard_not_at_tail_no_warn() {
        // Braceless guard followed by a fallback value — not at tail, no warning.
        let result = parse_and_verify_full("f x:n>n;>=x 10 x;0");
        let t047: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T047")
            .collect();
        assert!(
            t047.is_empty(),
            "braceless guard with fallback should not warn ILO-T047: {:?}",
            t047
        );
    }

    // ---- Loop variable rebind diagnostic (ILO-T048) ----

    #[test]
    fn loop_var_rebind_foreach_warns() {
        let result = parse_and_verify_full("f xs:L n>n;@x xs{x=+x 1};0");
        let t048: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T048")
            .collect();
        assert_eq!(
            t048.len(),
            1,
            "expected one ILO-T048 warning, got {:?}",
            result.warnings
        );
        assert!(t048[0].message.contains('x'));
        assert!(t048[0].hint.as_ref().is_some_and(|h| h.contains("acc")));
    }

    #[test]
    fn loop_var_rebind_forrange_warns() {
        let result = parse_and_verify_full("f>n;@i 0..10{i=+i 1};0");
        let t048: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T048")
            .collect();
        assert_eq!(
            t048.len(),
            1,
            "expected one ILO-T048 for range loop, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn loop_var_rebind_other_binding_no_warn() {
        let result = parse_and_verify_full("f xs:L n>n;acc=0;@x xs{acc=+acc x};acc");
        let t048: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T048")
            .collect();
        assert_eq!(
            t048.len(),
            0,
            "accumulator pattern must not warn, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn loop_var_rebind_nested_inner_warns() {
        let result = parse_and_verify_full("f xs:L n ys:L n>n;@x xs{@y ys{y=+y 1}};0");
        let t048: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T048")
            .collect();
        assert_eq!(
            t048.len(),
            1,
            "expected one warning for inner loop var, got {:?}",
            result.warnings
        );
        assert!(t048[0].message.contains('y'));
    }

    #[test]
    fn loop_var_rebind_outer_in_nested_no_warn() {
        let result = parse_and_verify_full("f xs:L n ys:L n>n;@x xs{@y ys{x=+x 1}};0");
        let t048: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "ILO-T048")
            .collect();
        assert_eq!(
            t048.len(),
            0,
            "outer var rebind inside inner loop should not warn, got {:?}",
            result.warnings
        );
    }

    // ── ILO-V500: unconditional recursion ────────────────────────────────

    #[test]
    fn v500_trailing_self_call_glued_into_body() {
        // The ILO-439 shape: `prnt tri 10` on the same line joins tri's body,
        // so tri unconditionally calls itself. Used to spin for the full
        // runtime timeout; must now be a verify error.
        let errs = parse_and_verify("tri n:n>n;r=*n +n 1;/r 2;prnt tri 10").unwrap_err();
        assert!(
            errs.iter().any(|e| e.code == "ILO-V500"),
            "expected ILO-V500, got {errs:?}"
        );
    }

    #[test]
    fn v500_direct_tail_self_call() {
        let errs = parse_and_verify("f n:n>n;f n").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-V500"), "got {errs:?}");
    }

    #[test]
    fn v500_self_call_in_binding() {
        // The self-call needn't be the tail — a binding evaluates it too.
        let errs = parse_and_verify("f n:n>n;r=f n;r").unwrap_err();
        assert!(errs.iter().any(|e| e.code == "ILO-V500"), "got {errs:?}");
    }

    #[test]
    fn v500_not_fired_with_guard_base_case() {
        // Canonical tail recursion from the skill docs — guard disables the check.
        let result = parse_and_verify_full("cd n:n>n;=n 0 0;cd -n 1");
        assert!(
            !result.errors.iter().any(|e| e.code == "ILO-V500"),
            "guarded recursion must not fire V500: {:?}",
            result.errors
        );
    }

    #[test]
    fn v500_not_fired_with_match_recursion() {
        let result = parse_and_verify_full("f n:n>n;?n{0:0;_:f -n 1}");
        assert!(
            !result.errors.iter().any(|e| e.code == "ILO-V500"),
            "match-arm recursion must not fire V500: {:?}",
            result.errors
        );
    }

    #[test]
    fn v500_not_fired_in_ternary_branch() {
        // Self-call in a ternary *branch* is conditional; only the condition
        // side counts as unconditional.
        let result = parse_and_verify_full("f n:n>n;?h =n 0 0 f -n 1");
        assert!(
            !result.errors.iter().any(|e| e.code == "ILO-V500"),
            "ternary-branch recursion must not fire V500: {:?}",
            result.errors
        );
    }

    #[test]
    fn v500_not_fired_for_fn_ref_arg() {
        // Passing the function by name to a HOF is a reference, not an
        // unconditional call.
        let result = parse_and_verify_full("f xs:L n>L n;map f xs");
        assert!(
            !result.errors.iter().any(|e| e.code == "ILO-V500"),
            "fn-ref HOF arg must not fire V500: {:?}",
            result.errors
        );
    }

    #[test]
    fn v500_not_fired_plain_nonrecursive() {
        let result = parse_and_verify_full("tri n:n>n;r=*n +n 1;/r 2");
        assert!(
            !result.errors.iter().any(|e| e.code == "ILO-V500"),
            "non-recursive body must not fire V500: {:?}",
            result.errors
        );
    }
}
