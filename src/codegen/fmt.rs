use crate::ast::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FmtMode {
    /// Compact wire format: single line per declaration, minimal whitespace.
    /// Suitable for LLM I/O.
    Dense,
    /// Human-readable: multi-line, 2-space indentation.
    /// Suitable for code review and diffs.
    Expanded,
}

const INDENT: &str = "  ";

/// Format a single declaration to a string.
pub fn format_decl(decl: &Decl, mode: FmtMode) -> String {
    let mut out = String::new();
    fmt_decl(&mut out, decl, mode);
    out
}

/// Format a type to its ilo type string (e.g. `"R t t"`, `"L n"`).
pub fn type_str(ty: &Type) -> String {
    fmt_type(ty)
}

pub fn format(program: &Program, mode: FmtMode) -> String {
    let decls: Vec<&Decl> = program
        .declarations
        .iter()
        .filter(|d| !matches!(d, Decl::Error { .. }))
        .collect();
    let sep = if mode == FmtMode::Expanded {
        "\n\n"
    } else {
        "\n"
    };
    let mut parts = Vec::with_capacity(decls.len());
    for decl in decls {
        let mut out = String::new();
        fmt_decl(&mut out, decl, mode);
        parts.push(out);
    }
    parts.join(sep)
}

/// Format a full `Program` for lossless re-parsing (used by `ilo test --distrust`
/// mutation testing). Unlike `format()`, this preserves `type_params`,
/// `effect_set`, `effect_sigils`, `req`/`ens` contracts, `Decl::Test` shadow
/// test blocks, and `Decl::Use` imports, and parenthesizes nested compound
/// call arguments so re-parsing never shifts operator/arity boundaries.
pub fn format_for_roundtrip(program: &Program) -> String {
    let mut parts = Vec::new();
    for decl in &program.declarations {
        if matches!(decl, Decl::Error { .. }) {
            continue;
        }
        let mut out = String::new();
        fmt_decl_roundtrip(&mut out, decl);
        if !out.is_empty() {
            parts.push(out);
        }
    }
    parts.join("\n")
}

fn fmt_decl_roundtrip(out: &mut String, decl: &Decl) {
    match decl {
        Decl::Function {
            name,
            type_params,
            params,
            return_type,
            effect_set,
            effect_sigils,
            precondition,
            postcondition,
            body,
            ..
        } => {
            out.push_str(name);
            if !type_params.is_empty() {
                out.push('<');
                for (i, (tp, bound)) in type_params.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(tp);
                    if *bound != Bound::Any {
                        out.push(':');
                        out.push_str(match bound {
                            Bound::Any => "Any",
                            Bound::Comparable => "Comparable",
                            Bound::Numeric => "Numeric",
                            Bound::Text => "Text",
                        });
                    }
                }
                out.push('>');
            }
            if !params.is_empty() {
                out.push(' ');
                out.push_str(&fmt_params(params));
            }
            out.push('>');
            out.push_str(&fmt_type(return_type));
            if let Some(es) = effect_set {
                out.push_str(" ^");
                out.push_str(&es.join("|"));
            }
            for sigil in effect_sigils {
                out.push(' ');
                out.push_str(&sigil.to_string());
            }
            if let Some(req) = precondition {
                out.push_str(" req ");
                out.push_str(&fmt_expr_rt(req));
            }
            if let Some(ens) = postcondition {
                out.push_str(" ens ");
                out.push_str(&fmt_expr_rt(ens));
            }
            if !body.is_empty() {
                out.push(';');
                out.push_str(&fmt_body_rt(body));
            }
        }
        Decl::Test {
            fn_name,
            assertions,
            ..
        } => {
            out.push_str("test ");
            out.push_str(fn_name);
            out.push_str(" { ");
            let items: Vec<String> = assertions
                .iter()
                .map(|a| match a {
                    TestAssertion::Ok {
                        fn_name: callee,
                        args,
                        expected,
                        ..
                    } => {
                        let mut toks = vec!["ok".to_string(), callee.clone()];
                        toks.extend(args.iter().map(fmt_literal));
                        toks.push(fmt_literal(expected));
                        toks.join(" ")
                    }
                    TestAssertion::Err {
                        fn_name: callee,
                        args,
                        expected_err,
                        ..
                    } => {
                        let mut toks = vec!["err".to_string(), callee.clone()];
                        toks.extend(args.iter().map(fmt_literal));
                        toks.push(fmt_literal(expected_err));
                        toks.join(" ")
                    }
                })
                .collect();
            out.push_str(&items.join("; "));
            out.push_str(" }");
        }
        Decl::Use {
            path,
            only,
            alias,
            predicate,
            alt_path,
            reexport,
            lazy,
            ..
        } => {
            out.push_str("use ");
            if let (Some(pred), Some(alt)) = (predicate, alt_path) {
                let ps = match pred {
                    UsePredicate::Wasm => "wasm",
                    UsePredicate::Native => "native",
                    UsePredicate::Test => "test",
                };
                out.push_str(&format!("?{ps} \"{path}\" : \"{alt}\""));
            } else {
                if *reexport {
                    out.push_str("re:");
                } else if *lazy {
                    out.push_str("lazy:");
                } else if let Some(al) = alias {
                    out.push_str(al);
                    out.push(':');
                }
                out.push_str(&format!("\"{path}\""));
                if let Some(names) = only {
                    out.push_str(" [");
                    out.push_str(&names.join(" "));
                    out.push(']');
                }
            }
        }
        other => fmt_decl(out, other, FmtMode::Dense),
    }
}

fn fmt_body_rt(stmts: &[Spanned<Stmt>]) -> String {
    stmts
        .iter()
        .map(|s| fmt_stmt_rt(&s.node))
        .collect::<Vec<_>>()
        .join(";")
}

fn fmt_stmt_rt(stmt: &Stmt) -> String {
    match stmt {
        Stmt::Let { name, value } => format!("{name}={}", fmt_expr_rt(value)),
        Stmt::Destructure { bindings, value } => {
            format!("{{{}}}={}", bindings.join(";"), fmt_expr_rt(value))
        }
        Stmt::Guard {
            condition,
            negated,
            body,
            else_body,
            braceless,
        } => {
            let neg = if *negated { "!" } else { "" };
            if *braceless {
                let body_s = if body.len() == 1 {
                    if let Stmt::Expr(e) = &body[0].node {
                        fmt_expr_rt(e)
                    } else {
                        fmt_body_rt(body)
                    }
                } else {
                    fmt_body_rt(body)
                };
                format!("{neg}{} {body_s}", fmt_expr_rt(condition))
            } else {
                let main = format!("{neg}{}{{ {} }}", fmt_expr_rt(condition), fmt_body_rt(body));
                match else_body {
                    Some(eb) => format!("{main}{{ {} }}", fmt_body_rt(eb)),
                    None => main,
                }
            }
        }
        Stmt::Match { subject, arms } => {
            let subj = subject
                .as_ref()
                .map(fmt_expr_rt)
                .unwrap_or_default();
            let arms_s: Vec<String> = arms
                .iter()
                .map(|a| format!("{}:{}", fmt_pattern(&a.pattern), fmt_body_rt(&a.body)))
                .collect();
            format!("?{subj}{{{}}}", arms_s.join(";"))
        }
        Stmt::ForEach {
            binding,
            collection,
            body,
        } => format!("@{binding} {}{{ {} }}", fmt_expr_rt(collection), fmt_body_rt(body)),
        Stmt::ForRange {
            binding,
            start,
            end,
            step,
            body,
        } => {
            let step_s = step
                .as_ref()
                .map(|s| format!(" by {}", fmt_expr_rt(s)))
                .unwrap_or_default();
            format!(
                "@{binding} {}..{}{step_s}{{ {} }}",
                fmt_expr_rt(start),
                fmt_expr_rt(end),
                fmt_body_rt(body)
            )
        }
        Stmt::While { condition, body } => {
            format!("wh {}{{ {} }}", fmt_expr_rt(condition), fmt_body_rt(body))
        }
        Stmt::Return(e) => format!("ret {}", fmt_expr_rt(e)),
        Stmt::Break(Some(e)) => format!("brk {}", fmt_expr_rt(e)),
        Stmt::Break(None) => "brk".to_string(),
        Stmt::Continue => "cnt".to_string(),
        Stmt::Defer { expr, kind } => {
            let kw = match kind {
                DeferKind::Always => "defer",
                DeferKind::OnError => "errdefer",
            };
            format!("{kw} {}", fmt_expr_rt(expr))
        }
        Stmt::Expr(e) => fmt_expr_rt(e),
    }
}

fn fmt_expr_arg_rt(expr: &Expr) -> String {
    match expr {
        Expr::BinOp { .. }
        | Expr::Call { .. }
        | Expr::Ternary { .. }
        | Expr::UnaryOp { .. }
        | Expr::NilCoalesce { .. }
        | Expr::With { .. } => format!("({})", fmt_expr_rt(expr)),
        _ => fmt_expr_rt(expr),
    }
}

fn fmt_expr_rt(expr: &Expr) -> String {
    match expr {
        Expr::BinOp { op, left, right } => {
            format!(
                "{} {} {}",
                fmt_binop(op),
                fmt_expr_arg_rt(left),
                fmt_expr_arg_rt(right)
            )
        }
        Expr::Call {
            function,
            args,
            unwrap,
        } => {
            let bang = match unwrap {
                UnwrapMode::None => "",
                UnwrapMode::Propagate => "!",
                UnwrapMode::Panic => "!!",
                UnwrapMode::PipePropagate => "",
            };
            if args.is_empty() {
                format!("{function}{bang}()")
            } else {
                let args_s: Vec<String> = args.iter().map(fmt_expr_arg_rt).collect();
                format!("{function}{bang} {}", args_s.join(" "))
            }
        }
        Expr::UnaryOp { op, operand } => match op {
            UnaryOp::Negate => format!("- {}", fmt_expr_arg_rt(operand)),
            UnaryOp::Not => format!("!{}", fmt_expr_arg_rt(operand)),
        },
        Expr::Ok(inner) => format!("~{}", fmt_expr_arg_rt(inner)),
        Expr::Err(inner) => format!("^{}", fmt_expr_arg_rt(inner)),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => format!(
            "?h {} {} {}",
            fmt_expr_arg_rt(condition),
            fmt_expr_arg_rt(then_expr),
            fmt_expr_arg_rt(else_expr)
        ),
        Expr::List(items) => {
            let items_s: Vec<String> = items.iter().map(fmt_expr_rt).collect();
            format!("[{}]", items_s.join(", "))
        }
        Expr::Match { subject, arms } => {
            let subj = subject
                .as_deref()
                .map(fmt_expr_rt)
                .unwrap_or_default();
            let arms_s: Vec<String> = arms
                .iter()
                .map(|a| format!("{}:{}", fmt_pattern(&a.pattern), fmt_body_rt(&a.body)))
                .collect();
            format!("?{subj}{{{}}}", arms_s.join(";"))
        }
        other => fmt_expr(other, FmtMode::Expanded),
    }
}

// ---- Declarations ----

fn fmt_decl(out: &mut String, decl: &Decl, mode: FmtMode) {
    match decl {
        Decl::Function {
            name,
            params,
            return_type,
            body,
            ..
        } => {
            let params_str = fmt_params(params);
            match mode {
                FmtMode::Dense => {
                    out.push_str(name);
                    if !params.is_empty() {
                        out.push(' ');
                        out.push_str(&params_str);
                    }
                    out.push('>');
                    out.push_str(&fmt_type(return_type));
                    if !body.is_empty() {
                        out.push(';');
                        out.push_str(&fmt_body_dense(body));
                    }
                }
                FmtMode::Expanded => {
                    out.push_str(name);
                    if !params.is_empty() {
                        out.push(' ');
                        out.push_str(&params_str);
                    }
                    out.push_str(" > ");
                    out.push_str(&fmt_type(return_type));
                    out.push('\n');
                    fmt_body_expanded(out, body, 1);
                }
            }
        }

        Decl::TypeDef { name, fields, .. } => match mode {
            FmtMode::Dense => {
                out.push_str("type ");
                out.push_str(name);
                out.push('{');
                for (i, f) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(';');
                    }
                    out.push_str(&f.name);
                    out.push(':');
                    out.push_str(&fmt_type(&f.ty));
                }
                out.push('}');
            }
            FmtMode::Expanded => {
                out.push_str("type ");
                out.push_str(name);
                out.push_str(" {\n");
                for f in fields {
                    out.push_str(INDENT);
                    out.push_str(&f.name);
                    out.push_str(": ");
                    out.push_str(&fmt_type(&f.ty));
                    out.push('\n');
                }
                out.push('}');
            }
        },

        Decl::Tool {
            name,
            description,
            params,
            return_type,
            timeout,
            retry,
            policy,
            ..
        } => {
            let params_str = fmt_params(params);
            let desc = escape_text(description);
            match mode {
                FmtMode::Dense => {
                    out.push_str("tool ");
                    out.push_str(name);
                    out.push('"');
                    out.push_str(&desc);
                    out.push('"');
                    if !params.is_empty() {
                        out.push(' ');
                        out.push_str(&params_str);
                    }
                    out.push('>');
                    out.push_str(&fmt_type(return_type));
                    let mut opts: Vec<String> = Vec::new();
                    if let Some(t) = timeout {
                        opts.push(format!("timeout:{}", fmt_num(*t)));
                    }
                    if let Some(r) = retry {
                        opts.push(format!("retry:{}", fmt_num(*r)));
                    }
                    if !opts.is_empty() {
                        out.push(' ');
                        out.push_str(&opts.join(","));
                    }
                    if let Some(p) = policy {
                        out.push(' ');
                        out.push_str(&fmt_policy_dense(p));
                    }
                }
                FmtMode::Expanded => {
                    out.push_str("tool ");
                    out.push_str(name);
                    out.push_str(" \"");
                    out.push_str(&desc);
                    out.push('"');
                    out.push('\n');
                    out.push_str(INDENT);
                    if !params.is_empty() {
                        out.push_str(&params_str);
                        out.push(' ');
                    }
                    out.push_str("> ");
                    out.push_str(&fmt_type(return_type));
                    let mut opts: Vec<String> = Vec::new();
                    if let Some(t) = timeout {
                        opts.push(format!("timeout: {}", fmt_num(*t)));
                    }
                    if let Some(r) = retry {
                        opts.push(format!("retry: {}", fmt_num(*r)));
                    }
                    if !opts.is_empty() {
                        out.push('\n');
                        out.push_str(INDENT);
                        out.push_str(&opts.join(", "));
                    }
                    if let Some(p) = policy {
                        out.push('\n');
                        out.push_str(INDENT);
                        out.push_str(&fmt_policy_expanded(p));
                    }
                }
            }
        }

        Decl::Alias { name, target, .. } => {
            out.push_str("alias ");
            out.push_str(name);
            out.push(' ');
            out.push_str(&fmt_type(target));
        }

        Decl::SumType { name, variants, .. } => {
            out.push_str("type ");
            out.push_str(name);
            out.push_str(" =");
            for (i, v) in variants.iter().enumerate() {
                if i > 0 {
                    out.push_str(" |");
                }
                out.push(' ');
                out.push_str(&v.name);
                if let Some(ty) = &v.payload {
                    out.push('(');
                    out.push_str(&fmt_type(ty));
                    out.push(')');
                }
            }
        }

        Decl::Use { .. } => {} // resolved before codegen — skip
        Decl::VersionPragma { version, .. } => {
            // Re-emit the pragma at the top of the formatted file.
            out.push('^');
            out.push_str(&format_version_pragma(*version));
            out.push('\n');
        }
        Decl::Error { .. } => {} // poison node — skip
        Decl::Test { .. } => {}  // shadow test block — not emitted as output code
    }
}

// ---- Params and types ----

fn fmt_params(params: &[Param]) -> String {
    params
        .iter()
        .map(|p| format!("{}:{}", p.name, fmt_type(&p.ty)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn fmt_type(ty: &Type) -> String {
    match ty {
        Type::Number => "n".to_string(),
        Type::Text => "t".to_string(),
        Type::Bool => "b".to_string(),
        Type::Any => "_".to_string(),
        Type::Optional(inner) => format!("O {}", fmt_type(inner)),
        Type::List(inner) => format!("L {}", fmt_type(inner)),
        Type::Map(k, v) => format!("M {} {}", fmt_type(k), fmt_type(v)),
        Type::Result(ok, err) => format!("R {} {}", fmt_type(ok), fmt_type(err)),
        Type::Sum(variants) => {
            let mut s = "S".to_string();
            for v in variants {
                s.push(' ');
                s.push_str(v);
            }
            s
        }
        Type::Fn(params, ret) => {
            let mut s = "F".to_string();
            for p in params {
                s.push(' ');
                s.push_str(&fmt_type(p));
            }
            s.push(' ');
            s.push_str(&fmt_type(ret));
            s
        }
        Type::Named(name) => name.clone(),
        Type::U32 => "U32".to_string(),
        Type::U64 => "U64".to_string(),
        Type::I64 => "I64".to_string(),
    }
}

// ---- Dense body / statement formatting ----

fn fmt_body_dense(stmts: &[Spanned<Stmt>]) -> String {
    stmts
        .iter()
        .map(|s| fmt_stmt_dense(&s.node))
        .collect::<Vec<_>>()
        .join(";")
}

fn fmt_stmt_dense(stmt: &Stmt) -> String {
    match stmt {
        Stmt::Let { name, value } => format!("{}={}", name, fmt_expr(value, FmtMode::Dense)),
        Stmt::Destructure { bindings, value } => {
            format!(
                "{{{}}}={}",
                bindings.join(";"),
                fmt_expr(value, FmtMode::Dense)
            )
        }
        Stmt::Guard {
            condition,
            negated,
            body,
            else_body,
            braceless,
        } => {
            let prefix = if *negated { "!" } else { "" };
            if *braceless {
                // Braceless guard: cond expr (single expression, no braces)
                let body_str = if body.len() == 1 {
                    if let Stmt::Expr(ref e) = body[0].node {
                        fmt_expr(e, FmtMode::Dense)
                    } else {
                        fmt_body_dense(body)
                    }
                } else {
                    fmt_body_dense(body)
                };
                format!(
                    "{}{} {}",
                    prefix,
                    fmt_expr(condition, FmtMode::Dense),
                    body_str
                )
            } else {
                let main = format!(
                    "{}{}{{{}}}",
                    prefix,
                    fmt_expr(condition, FmtMode::Dense),
                    fmt_body_dense(body)
                );
                if let Some(eb) = else_body {
                    format!("{}{{{}}}", main, fmt_body_dense(eb))
                } else {
                    main
                }
            }
        }
        Stmt::Match { subject, arms } => {
            let subj = subject
                .as_ref()
                .map(|e| fmt_expr(e, FmtMode::Dense))
                .unwrap_or_default();
            format!("?{}{{{}}}", subj, fmt_arms_dense(arms))
        }
        Stmt::ForEach {
            binding,
            collection,
            body,
        } => {
            format!(
                "@{} {}{{{}}}",
                binding,
                fmt_expr(collection, FmtMode::Dense),
                fmt_body_dense(body)
            )
        }
        Stmt::ForRange {
            binding,
            start,
            end,
            step,
            body,
        } => {
            let step_part = if let Some(st) = step {
                format!(" by {}", fmt_expr(st, FmtMode::Dense))
            } else {
                String::new()
            };
            format!(
                "@{} {}..{}{}{{{}}}",
                binding,
                fmt_expr(start, FmtMode::Dense),
                fmt_expr(end, FmtMode::Dense),
                step_part,
                fmt_body_dense(body)
            )
        }
        Stmt::While { condition, body } => {
            format!(
                "wh {}{{{}}}",
                fmt_expr(condition, FmtMode::Dense),
                fmt_body_dense(body)
            )
        }
        Stmt::Return(e) => format!("ret {}", fmt_expr(e, FmtMode::Dense)),
        Stmt::Break(Some(e)) => format!("brk {}", fmt_expr(e, FmtMode::Dense)),
        Stmt::Break(None) => "brk".to_string(),
        Stmt::Continue => "cnt".to_string(),
        Stmt::Defer { expr, kind } => {
            let kw = match kind {
                DeferKind::Always => "defer",
                DeferKind::OnError => "errdefer",
            };
            format!("{} {}", kw, fmt_expr(expr, FmtMode::Dense))
        }
        Stmt::Expr(e) => fmt_expr(e, FmtMode::Dense),
    }
}

fn fmt_arms_dense(arms: &[MatchArm]) -> String {
    arms.iter()
        .map(|arm| {
            let body = fmt_body_dense(&arm.body);
            format!("{}:{}", fmt_pattern(&arm.pattern), body)
        })
        .collect::<Vec<_>>()
        .join(";")
}

// ---- Expanded body / statement formatting ----

fn fmt_body_expanded(out: &mut String, stmts: &[Spanned<Stmt>], indent_level: usize) {
    for s in stmts {
        fmt_stmt_expanded(out, &s.node, indent_level);
    }
}

fn fmt_stmt_expanded(out: &mut String, stmt: &Stmt, indent_level: usize) {
    let ind = INDENT.repeat(indent_level);
    match stmt {
        Stmt::Let { name, value } => {
            out.push_str(&ind);
            out.push_str(name);
            out.push_str(" = ");
            out.push_str(&fmt_expr(value, FmtMode::Expanded));
            out.push('\n');
        }
        Stmt::Destructure { bindings, value } => {
            out.push_str(&ind);
            out.push('{');
            out.push_str(&bindings.join(";"));
            out.push_str("} = ");
            out.push_str(&fmt_expr(value, FmtMode::Expanded));
            out.push('\n');
        }
        Stmt::Guard {
            condition,
            negated,
            body,
            else_body,
            ..
        } => {
            let prefix = if *negated { "!" } else { "" };
            out.push_str(&ind);
            out.push_str(prefix);
            out.push_str(&fmt_expr(condition, FmtMode::Expanded));
            out.push_str(" {\n");
            fmt_body_expanded(out, body, indent_level + 1);
            out.push_str(&ind);
            out.push('}');
            if let Some(eb) = else_body {
                out.push_str(" {\n");
                fmt_body_expanded(out, eb, indent_level + 1);
                out.push_str(&ind);
                out.push_str("}\n");
            } else {
                out.push('\n');
            }
        }
        Stmt::Match { subject, arms } => {
            out.push_str(&ind);
            out.push('?');
            if let Some(e) = subject {
                out.push(' ');
                out.push_str(&fmt_expr(e, FmtMode::Expanded));
                out.push(' ');
            } else {
                out.push(' ');
            }
            out.push_str("{\n");
            for arm in arms {
                fmt_arm_expanded(out, arm, indent_level + 1);
            }
            out.push_str(&ind);
            out.push_str("}\n");
        }
        Stmt::ForEach {
            binding,
            collection,
            body,
        } => {
            out.push_str(&ind);
            out.push('@');
            out.push(' ');
            out.push_str(binding);
            out.push(' ');
            out.push_str(&fmt_expr(collection, FmtMode::Expanded));
            out.push_str(" {\n");
            fmt_body_expanded(out, body, indent_level + 1);
            out.push_str(&ind);
            out.push_str("}\n");
        }
        Stmt::ForRange {
            binding,
            start,
            end,
            step,
            body,
        } => {
            out.push_str(&ind);
            out.push('@');
            out.push(' ');
            out.push_str(binding);
            out.push(' ');
            out.push_str(&fmt_expr(start, FmtMode::Expanded));
            out.push_str("..");
            out.push_str(&fmt_expr(end, FmtMode::Expanded));
            if let Some(st) = step {
                out.push_str(" by ");
                out.push_str(&fmt_expr(st, FmtMode::Expanded));
            }
            out.push_str(" {\n");
            fmt_body_expanded(out, body, indent_level + 1);
            out.push_str(&ind);
            out.push_str("}\n");
        }
        Stmt::While { condition, body } => {
            out.push_str(&ind);
            out.push_str("wh ");
            out.push_str(&fmt_expr(condition, FmtMode::Expanded));
            out.push_str(" {\n");
            fmt_body_expanded(out, body, indent_level + 1);
            out.push_str(&ind);
            out.push_str("}\n");
        }
        Stmt::Return(e) => {
            out.push_str(&ind);
            out.push_str("ret ");
            out.push_str(&fmt_expr(e, FmtMode::Expanded));
            out.push('\n');
        }
        Stmt::Break(Some(e)) => {
            out.push_str(&ind);
            out.push_str("brk ");
            out.push_str(&fmt_expr(e, FmtMode::Expanded));
            out.push('\n');
        }
        Stmt::Break(None) => {
            out.push_str(&ind);
            out.push_str("brk\n");
        }
        Stmt::Continue => {
            out.push_str(&ind);
            out.push_str("cnt\n");
        }
        Stmt::Defer { expr, kind } => {
            let kw = match kind {
                DeferKind::Always => "defer",
                DeferKind::OnError => "errdefer",
            };
            out.push_str(&ind);
            out.push_str(kw);
            out.push(' ');
            out.push_str(&fmt_expr(expr, FmtMode::Expanded));
            out.push('\n');
        }
        Stmt::Expr(e) => {
            out.push_str(&ind);
            out.push_str(&fmt_expr(e, FmtMode::Expanded));
            out.push('\n');
        }
    }
}

fn fmt_arm_expanded(out: &mut String, arm: &MatchArm, indent_level: usize) {
    let ind = INDENT.repeat(indent_level);
    out.push_str(&ind);
    out.push_str(&fmt_pattern(&arm.pattern));
    out.push_str(":\n");
    fmt_body_expanded(out, &arm.body, indent_level + 1);
}

// ---- Expressions ----
// In Dense mode: operators glue to first operand (e.g. `>=sp 1000`)
// In Expanded mode: space between operator and operand (e.g. `>= sp 1000`)

fn fmt_expr(expr: &Expr, mode: FmtMode) -> String {
    match expr {
        Expr::Literal(lit) => fmt_literal(lit),
        Expr::Ref(name) => name.clone(),
        Expr::Field {
            object,
            field,
            safe,
        } => {
            let dot = if *safe { ".?" } else { "." };
            format!("{}{}{}", fmt_expr(object, mode), dot, field)
        }
        Expr::Index {
            object,
            index,
            safe,
        } => {
            let dot = if *safe { ".?" } else { "." };
            format!("{}{}{}", fmt_expr(object, mode), dot, index)
        }
        Expr::Call {
            function,
            args,
            unwrap,
        } => {
            let bang = match unwrap {
                UnwrapMode::None => "",
                UnwrapMode::Propagate => "!",
                UnwrapMode::Panic => "!!",
                UnwrapMode::PipePropagate => "", // implicit — injected by >> desugaring
            };
            if args.is_empty() {
                format!("{}{}()", function, bang)
            } else {
                let args_str: Vec<String> = args.iter().map(|a| fmt_expr(a, mode)).collect();
                format!("{}{} {}", function, bang, args_str.join(" "))
            }
        }
        Expr::BinOp { op, left, right } => match mode {
            FmtMode::Dense => {
                format!(
                    "{}{} {}",
                    fmt_binop(op),
                    fmt_expr(left, mode),
                    fmt_expr(right, mode)
                )
            }
            FmtMode::Expanded => {
                format!(
                    "{} {} {}",
                    fmt_binop(op),
                    fmt_expr(left, mode),
                    fmt_expr(right, mode)
                )
            }
        },
        Expr::UnaryOp { op, operand } => {
            let inner = fmt_expr(operand, mode);
            match (op, mode) {
                // Add a space to avoid "--" being lexed as a comment token.
                (UnaryOp::Negate, _) => format!("- {}", inner),
                (UnaryOp::Not, FmtMode::Dense) => format!("!{}", inner),
                (UnaryOp::Not, FmtMode::Expanded) => format!("! {}", inner),
            }
        }
        Expr::Ok(inner) => match mode {
            FmtMode::Dense => format!("~{}", fmt_expr(inner, mode)),
            FmtMode::Expanded => format!("~ {}", fmt_expr(inner, mode)),
        },
        Expr::Err(inner) => match mode {
            FmtMode::Dense => format!("^{}", fmt_expr(inner, mode)),
            FmtMode::Expanded => format!("^ {}", fmt_expr(inner, mode)),
        },
        Expr::List(items) => {
            let items_str: Vec<String> = items.iter().map(|i| fmt_expr(i, mode)).collect();
            format!("[{}]", items_str.join(", "))
        }
        Expr::AnonRecord { fields } => {
            let fields_str: Vec<String> = fields
                .iter()
                .map(|(n, v)| format!("{}:{}", n, fmt_expr(v, mode)))
                .collect();
            format!("{{{}}}", fields_str.join(" "))
        }
        Expr::Record { type_name, fields } => {
            if fields.is_empty() {
                return type_name.clone();
            }
            let fields_str: Vec<String> = fields
                .iter()
                .map(|(n, v)| format!("{}:{}", n, fmt_expr(v, mode)))
                .collect();
            format!("{} {}", type_name, fields_str.join(" "))
        }
        // Match expressions stay dense — they appear in expression position.
        Expr::Match { subject, arms } => {
            let subj = subject
                .as_ref()
                .map(|e| fmt_expr(e, mode))
                .unwrap_or_default();
            format!("?{}{{{}}}", subj, fmt_arms_dense(arms))
        }
        Expr::NilCoalesce { value, default } => {
            format!("{}??{}", fmt_expr(value, mode), fmt_expr(default, mode))
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            format!(
                "?{} {} {}",
                fmt_expr(condition, mode),
                fmt_expr(then_expr, mode),
                fmt_expr(else_expr, mode)
            )
        }
        Expr::With { object, updates } => {
            let updates_str: Vec<String> = updates
                .iter()
                .map(|(n, v)| format!("{}:{}", n, fmt_expr(v, mode)))
                .collect();
            format!("{} with {}", fmt_expr(object, mode), updates_str.join(" "))
        }
        Expr::MakeClosure { fn_name, captures } => {
            // Synthetic node from inline-lambda lifting. There is no surface
            // syntax for `MakeClosure` because the user wrote `(p>r;body)`
            // and the lifter rewrote it. Render as the lifted fn name plus a
            // bracketed capture list — useful for ast-dump / debug; the
            // round-trip parse won't reproduce this exact form but it keeps
            // the printer total.
            let caps: Vec<String> = captures.iter().map(|c| fmt_expr(c, mode)).collect();
            format!("{}[{}]", fn_name, caps.join(" "))
        }
        Expr::Todo(reason) => format!("todo {}", fmt_expr(reason, mode)),
        Expr::Panic(reason) => format!("panic {}", fmt_expr(reason, mode)),
    }
}

// ---- Patterns and literals ----

fn fmt_pattern(pat: &Pattern) -> String {
    match pat {
        Pattern::Wildcard => "_".to_string(),
        Pattern::Ok(binding) => format!("~{}", binding),
        Pattern::Err(binding) => format!("^{}", binding),
        Pattern::Literal(lit) => fmt_literal(lit),
        Pattern::TypeIs { ty, binding } => format!("{} {}", fmt_type(ty), binding),
        Pattern::Variant { tag, binding } => match binding {
            Some(b) => format!("{tag}({b})"),
            None => tag.clone(),
        },
        Pattern::Or(alts) => alts.iter().map(fmt_pattern).collect::<Vec<_>>().join("|"),
    }
}

fn fmt_literal(lit: &Literal) -> String {
    match lit {
        Literal::Number(n) => fmt_num(*n),
        Literal::Text(s) => format!("\"{}\"", escape_text(s)),
        Literal::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Literal::Nil => "nil".to_string(),
    }
}

/// Format a version pragma float as `YY.M` (e.g. `26.5`), preserving the
/// minor component even when it would be zero (i.e. `26.0` → `"26.0"`).
fn format_version_pragma(v: f64) -> String {
    let major = v.trunc() as u32;
    let minor = ((v - v.trunc()) * 100.0).round() as u32;
    format!("{}.{}", major, minor)
}

fn fmt_num(n: f64) -> String {
    if n == (n as i64) as f64 && n.is_finite() {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

/// Format a `ToolPolicy` in dense mode: `policy{domain:"api.example.com",tokens:500,rate:10}`
fn fmt_policy_dense(p: &crate::ast::ToolPolicy) -> String {
    let mut fields: Vec<String> = Vec::new();
    if let Some(d) = &p.domain {
        fields.push(format!("domain:\"{}\"", escape_text(d)));
    }
    if let Some(t) = p.tokens {
        fields.push(format!("tokens:{}", fmt_num(t)));
    }
    if let Some(r) = p.rate {
        fields.push(format!("rate:{}", fmt_num(r)));
    }
    if fields.is_empty() {
        String::new()
    } else {
        format!("policy{{{}}}", fields.join(","))
    }
}

/// Format a `ToolPolicy` in expanded mode: `policy{domain: "...", tokens: ..., rate: ...}`
fn fmt_policy_expanded(p: &crate::ast::ToolPolicy) -> String {
    let mut fields: Vec<String> = Vec::new();
    if let Some(d) = &p.domain {
        fields.push(format!("domain: \"{}\"", escape_text(d)));
    }
    if let Some(t) = p.tokens {
        fields.push(format!("tokens: {}", fmt_num(t)));
    }
    if let Some(r) = p.rate {
        fields.push(format!("rate: {}", fmt_num(r)));
    }
    if fields.is_empty() {
        String::new()
    } else {
        format!("policy{{{}}}", fields.join(", "))
    }
}

fn escape_text(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn fmt_binop(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Subtract => "-",
        BinOp::Multiply => "*",
        BinOp::Divide => "/",
        BinOp::Equals => "=",
        BinOp::NotEquals => "!=",
        BinOp::GreaterThan => ">",
        BinOp::LessThan => "<",
        BinOp::GreaterOrEqual => ">=",
        BinOp::LessOrEqual => "<=",
        BinOp::And => "&",
        BinOp::Or => "|",
        BinOp::Append => "+=",
    }
}

// ---- Tests ----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer, parser};

    fn parse(source: &str) -> Program {
        let tokens = lexer::lex(source).unwrap();
        let token_spans = tokens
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
        let (mut prog, errs) = parser::parse(token_spans);
        assert!(errs.is_empty(), "parse errors in test: {:?}", errs);
        prog.source = Some(source.to_string());
        prog
    }

    fn dense(source: &str) -> String {
        format(&parse(source), FmtMode::Dense)
    }

    fn expanded(source: &str) -> String {
        format(&parse(source), FmtMode::Expanded)
    }

    // Round-trip: dense(parse(dense(parse(src)))) == dense(parse(src))
    // Compares formatted strings rather than AST nodes, which avoids span differences.
    fn assert_round_trip(source: &str) {
        let prog = parse(source);
        let formatted = format(&prog, FmtMode::Dense);
        let prog2 = parse(&formatted);
        let formatted2 = format(&prog2, FmtMode::Dense);
        assert_eq!(
            formatted, formatted2,
            "round-trip mismatch\n  original:  {source}\n  formatted: {formatted}\n  re-formatted: {formatted2}"
        );
    }

    // Idempotency: dense(parse(dense(parse(src)))) == dense(parse(src))
    fn assert_idempotent(source: &str) {
        let first = dense(source);
        let second = dense(&first);
        assert_eq!(first, second, "formatter not idempotent for: {source}");
    }

    #[test]
    fn dense_simple_function() {
        let s = dense("tot p:n q:n r:n>n;s=*p q;t=*s r;+s t");
        assert_eq!(s, "tot p:n q:n r:n>n;s=*p q;t=*s r;+s t");
    }

    #[test]
    fn dense_zero_arg_call() {
        let s = dense("f>t;make-id()");
        assert_eq!(s, "f>t;make-id()");
    }

    #[test]
    fn dense_guard() {
        let s = dense(r#"cls sp:n>t;>=sp 1000{"gold"};>=sp 500{"silver"};"bronze""#);
        assert!(s.contains(r#">= sp 1000{"gold"}"#) || s.contains(r#">=sp 1000{"gold"}"#));
    }

    #[test]
    fn dense_negated_guard() {
        let s = dense(r#"f x:b>t;!x{"nope"};"ok""#);
        assert!(s.contains(r#"!x{"nope"}"#));
    }

    #[test]
    fn dense_match_stmt() {
        let s = dense(r#"f x:t>n;?x{"a":1;"b":2;_:0}"#);
        assert!(s.contains(r#"?x{"a":1;"b":2;_:0}"#));
    }

    #[test]
    fn dense_foreach() {
        let s = dense("f xs:L n>L n;@x xs{+x 1}");
        assert!(s.contains("@x xs{"));
    }

    #[test]
    fn dense_type_def() {
        let s = dense("type point{x:n;y:n}");
        assert_eq!(s, "type point{x:n;y:n}");
    }

    #[test]
    fn dense_tool() {
        let s = dense(r#"tool send-email"Send an email" to:t body:t>R _ t timeout:30,retry:3"#);
        assert!(s.contains(r#"tool send-email"Send an email""#));
        assert!(s.contains("timeout:30"));
        assert!(s.contains("retry:3"));
    }

    #[test]
    fn dense_ok_err() {
        let s = dense("f x:n>R n t;~x");
        assert!(s.contains("~x"));
        let s = dense(r#"f x:n>R n t;^"bad""#);
        assert!(s.contains(r#"^"bad""#));
    }

    #[test]
    fn dense_list_literal() {
        let s = dense("f>L n;[1, 2, 3]");
        assert!(s.contains("[1, 2, 3]"));
    }

    #[test]
    fn dense_record() {
        let s = dense("f x:n>point;point x:x y:10");
        assert!(s.contains("point x:x y:10"));
    }

    #[test]
    fn dense_with_expr() {
        let s = dense("f x:order>order;x with total:100");
        assert!(s.contains("x with total:100"));
    }

    #[test]
    fn dense_logical_ops() {
        let s = dense("f a:b b:b>b;&a b");
        assert!(s.contains("&a b"));
        let s = dense("f a:b b:b>b;|a b");
        assert!(s.contains("|a b"));
    }

    #[test]
    fn dense_list_append() {
        let s = dense("f xs:L n>L n;+=xs 1");
        assert!(s.contains("+=xs 1"));
    }

    #[test]
    fn dense_complex_types() {
        let s = dense("f x:L n>R n t;~x.0");
        assert!(s.contains("L n"));
        assert!(s.contains("R n t"));
    }

    #[test]
    fn dense_not_equals() {
        let s = dense("f a:n b:n>b;!=a b");
        assert!(s.contains("!=a b"));
    }

    #[test]
    fn dense_bool_literals() {
        let s = dense("f>b;true");
        assert!(s.contains("true"));
        let s = dense("f>b;false");
        assert!(s.contains("false"));
    }

    #[test]
    fn dense_float_literal() {
        let s = dense("f>n;3.14");
        assert!(s.contains("3.14"));
    }

    #[test]
    fn dense_nested_prefix_ops() {
        let s = dense("f a:n b:n c:n>n;+*a b c");
        assert!(s.contains("+*a b c"), "got: {s}");
    }

    #[test]
    fn dense_unary_negate() {
        let s = dense("f x:n>n;-x");
        // May have a space: "- x" to avoid "--"
        let parsed_back = parse(&s);
        assert!(matches!(parsed_back.declarations[0], Decl::Function { .. }));
    }

    #[test]
    fn dense_logical_not() {
        let s = dense("f x:b>b;!x");
        assert!(s.contains("!x"));
    }

    // ---- Round-trip tests ----

    #[test]
    fn round_trip_simple() {
        assert_round_trip("tot p:n q:n r:n>n;s=*p q;t=*s r;+s t");
    }

    #[test]
    fn round_trip_guard() {
        assert_round_trip(r#"cls sp:n>t;>=sp 1000{"gold"};>=sp 500{"silver"};"bronze""#);
    }

    #[test]
    fn round_trip_match() {
        assert_round_trip(r#"f x:t>n;?x{"a":1;"b":2;_:0}"#);
    }

    #[test]
    fn round_trip_foreach() {
        assert_round_trip("f xs:L n>L n;@x xs{+x 1}");
    }

    #[test]
    fn round_trip_ok_err() {
        assert_round_trip("f x:n>R n t;~x");
        assert_round_trip(r#"f x:n>R n t;^"bad""#);
    }

    #[test]
    fn round_trip_record_with() {
        assert_round_trip("f x:order>order;x with total:100");
    }

    #[test]
    fn round_trip_typedef() {
        assert_round_trip("type point{x:n;y:n}");
    }

    #[test]
    fn round_trip_tool() {
        assert_round_trip(r#"tool send-email"Send an email" to:t body:t>R _ t timeout:30,retry:3"#);
    }

    #[test]
    fn round_trip_example_01() {
        assert_round_trip(&std::fs::read_to_string("examples/01-simple-function.@").unwrap());
    }

    #[test]
    fn round_trip_example_02() {
        assert_round_trip(&std::fs::read_to_string("examples/02-with-dependencies.@").unwrap());
    }

    #[test]
    fn round_trip_example_03() {
        assert_round_trip(&std::fs::read_to_string("examples/03-data-transform.@").unwrap());
    }

    #[test]
    fn round_trip_example_04() {
        assert_round_trip(&std::fs::read_to_string("examples/04-tool-interaction.@").unwrap());
    }

    #[test]
    fn round_trip_example_05() {
        assert_round_trip(&std::fs::read_to_string("examples/05-workflow.@").unwrap());
    }

    // ---- Idempotency tests ----

    #[test]
    fn idempotent_simple() {
        assert_idempotent("tot p:n q:n r:n>n;s=*p q;t=*s r;+s t");
    }

    #[test]
    fn idempotent_guard() {
        assert_idempotent(r#"cls sp:n>t;>=sp 1000{"gold"};>=sp 500{"silver"};"bronze""#);
    }

    #[test]
    fn idempotent_example_04() {
        assert_idempotent(&std::fs::read_to_string("examples/04-tool-interaction.@").unwrap());
    }

    #[test]
    fn idempotent_example_05() {
        assert_idempotent(&std::fs::read_to_string("examples/05-workflow.@").unwrap());
    }

    // ---- Expanded format structure tests ----

    #[test]
    fn expanded_simple_function() {
        let s = expanded("tot p:n q:n r:n>n;s=*p q;t=*s r;+s t");
        assert!(s.starts_with("tot p:n q:n r:n > n\n"), "got: {s}");
        assert!(s.contains("  s = * p q\n"), "got: {s}");
        assert!(s.contains("  t = * s r\n"), "got: {s}");
        assert!(s.contains("  + s t\n"), "got: {s}");
    }

    #[test]
    fn expanded_guard() {
        let s = expanded(r#"cls sp:n>t;>=sp 1000{"gold"};>=sp 500{"silver"};"bronze""#);
        assert!(s.contains("> t\n"), "got: {s}");
        assert!(s.contains(">= sp 1000 {\n"), "got: {s}");
        assert!(s.contains(r#"    "gold""#), "got: {s}");
    }

    #[test]
    fn expanded_match() {
        let s = expanded(r#"f x:t>n;?x{"a":1;"b":2;_:0}"#);
        assert!(s.contains("  ? x {\n"), "got: {s}");
        assert!(s.contains("  \"a\":\n"), "got: {s}");
        assert!(s.contains("    1\n"), "got: {s}");
        assert!(s.contains("  _:\n"), "got: {s}");
    }

    #[test]
    fn expanded_foreach() {
        let s = expanded("f xs:L n>L n;@x xs{+x 1}");
        assert!(s.contains("  @ x xs {\n"), "got: {s}");
        assert!(s.contains("    + x 1\n"), "got: {s}");
    }

    #[test]
    fn expanded_typedef() {
        let s = expanded("type point{x:n;y:n}");
        assert!(s.starts_with("type point {\n"), "got: {s}");
        assert!(s.contains("  x: n\n"), "got: {s}");
        assert!(s.contains("  y: n\n"), "got: {s}");
    }

    #[test]
    fn expanded_tool() {
        let s = expanded(r#"tool send-email"Send an email" to:t body:t>R _ t timeout:30,retry:3"#);
        assert!(
            s.contains("tool send-email \"Send an email\"\n"),
            "got: {s}"
        );
        assert!(s.contains("> R _ t\n"), "got: {s}");
        assert!(s.contains("timeout: 30"), "got: {s}");
        assert!(s.contains("retry: 3"), "got: {s}");
    }

    #[test]
    fn expanded_multiple_decls_separated_by_blank_line() {
        let s = expanded(&std::fs::read_to_string("examples/03-data-transform.@").unwrap());
        // Two declarations should be separated by a blank line in expanded mode.
        assert!(
            s.contains("\n\n"),
            "expected blank line between decls, got: {s}"
        );
    }

    #[test]
    fn expanded_no_params_function() {
        let s = expanded("f>n;42");
        assert!(s.starts_with("f > n\n"), "got: {s}");
    }

    #[test]
    fn expanded_workflow() {
        let s = expanded(&std::fs::read_to_string("examples/05-workflow.@").unwrap());
        assert!(s.contains("chk"), "got: {s}");
        assert!(
            s.contains("  ? {\n"),
            "expected expanded match arms, got: {s}"
        );
        // Nested match arms are indented further
        assert!(
            s.contains("      ? {\n") || s.contains("    ? {\n"),
            "got: {s}"
        );
    }

    #[test]
    fn error_decl_skipped() {
        use crate::ast::{Decl, Span};
        let mut prog = parse("f x:n>n;*x 2");
        prog.declarations.push(Decl::Error {
            span: Span::UNKNOWN,
        });
        let s = format(&prog, FmtMode::Dense);
        assert!(s.contains("f x:n>n;*x 2"), "got: {s}");
        // Error node produces no output
        assert!(!s.contains("Error"), "got: {s}");
    }

    // ---- Braceless guards ----

    #[test]
    fn braceless_guard_preserves_braceless() {
        // Braceless guards should stay braceless in dense format
        let prog = parse(r#"cls sp:n>t;>=sp 1000 "gold";>=sp 500 "silver";"bronze""#);
        let s = format(&prog, FmtMode::Dense);
        assert_eq!(
            s, r#"cls sp:n>t;>=sp 1000 "gold";>=sp 500 "silver";"bronze""#,
            "braceless guard should stay braceless: {s}"
        );
    }

    #[test]
    fn braceless_guard_round_trip() {
        // Braceless → format(braced) → parse → format(braced) should be stable
        let prog = parse(r#"cls sp:n>t;>=sp 1000 "gold";>=sp 500 "silver";"bronze""#);
        let formatted = format(&prog, FmtMode::Dense);
        let prog2 = parse(&formatted);
        let formatted2 = format(&prog2, FmtMode::Dense);
        assert_eq!(
            formatted, formatted2,
            "braceless guard round-trip mismatch:\n  formatted: {formatted}\n  re-formatted: {formatted2}"
        );
    }

    #[test]
    fn braceless_guard_expanded() {
        let prog = parse(r#"cls sp:n>t;>=sp 1000 "gold";"bronze""#);
        let s = format(&prog, FmtMode::Expanded);
        assert!(
            s.contains(">= sp 1000 {"),
            "expanded should have braces: {s}"
        );
        assert!(s.contains("\"gold\""), "expanded should contain body: {s}");
    }

    #[test]
    fn dense_while() {
        let s = dense("f>n;wh true{42}");
        assert!(s.contains("wh true{42}"), "got: {s}");
    }

    #[test]
    fn expanded_while() {
        let s = expanded("f>n;i=0;wh <i 5{i=+i 1}");
        assert!(s.contains("wh < i 5 {\n"), "got: {s}");
    }

    #[test]
    fn round_trip_while() {
        assert_round_trip("f>n;i=0;wh <i 5{i=+i 1};i");
    }

    #[test]
    fn dense_range() {
        let s = dense("f>n;@i 0..3{i}");
        assert!(s.contains("@i 0..3{i}"), "got: {s}");
    }

    #[test]
    fn expanded_range() {
        let s = expanded("f>n;@i 0..3{i}");
        assert!(s.contains("  @ i 0..3 {\n"), "got: {s}");
        assert!(s.contains("    i\n"), "got: {s}");
    }

    #[test]
    fn round_trip_range() {
        assert_round_trip("f>n;@i 0..3{i}");
    }

    #[test]
    fn round_trip_range_with_var() {
        assert_round_trip("f n:n>n;@i 0..n{i}");
    }

    #[test]
    fn dense_ret() {
        let s = dense("f x:n>n;ret +x 1");
        assert!(s.contains("ret +x 1"), "got: {s}");
    }

    #[test]
    fn expanded_ret() {
        let s = expanded("f x:n>n;ret +x 1");
        assert!(s.contains("  ret + x 1\n"), "got: {s}");
    }

    #[test]
    fn round_trip_ret() {
        assert_round_trip("f x:n>n;>x 0{ret x};0");
    }

    // ---- Type alias formatting ----

    #[test]
    fn dense_alias() {
        assert_eq!(dense("alias res R n t"), "alias res R n t");
    }

    #[test]
    fn expanded_alias() {
        assert_eq!(expanded("alias res R n t"), "alias res R n t");
    }

    #[test]
    fn dense_alias_list() {
        assert_eq!(dense("alias ids L n"), "alias ids L n");
    }

    #[test]
    fn round_trip_alias() {
        assert_round_trip("alias res R n t");
    }

    #[test]
    fn round_trip_alias_with_function() {
        assert_round_trip("alias res R n t\nf x:n>res;~x");
    }

    // ---- Coverage tests for newer features ----

    #[test]
    fn dense_brk_value() {
        let s = dense("f>n;wh true{brk 99}");
        assert!(s.contains("brk 99"), "got: {s}");
    }

    #[test]
    fn expanded_brk_value() {
        let s = expanded("f>n;wh true{brk 99}");
        assert!(s.contains("brk 99"), "got: {s}");
    }

    #[test]
    fn dense_cnt() {
        let s = dense("f>n;wh true{cnt}");
        assert!(s.contains("cnt"), "got: {s}");
    }

    #[test]
    fn expanded_cnt() {
        let s = expanded("f>n;wh true{cnt}");
        assert!(s.contains("cnt"), "got: {s}");
    }

    #[test]
    fn dense_nil_coalesce() {
        let s = dense("f x:n>n;x??42");
        assert!(s.contains("??"), "got: {s}");
    }

    #[test]
    fn round_trip_nil_coalesce() {
        assert_round_trip("f x:n>n;x??42");
    }

    #[test]
    fn dense_safe_field() {
        let s = dense("f x:n>n;x.?name");
        assert!(s.contains(".?name"), "got: {s}");
    }

    #[test]
    fn round_trip_safe_field() {
        assert_round_trip("f x:n>n;x.?name");
    }

    // ---- Destructuring bind tests ----

    #[test]
    fn dense_destructure() {
        let s = dense("type pt{x:n;y:n}\nf p:pt>n;{x;y}=p;+x y");
        assert!(s.contains("{x;y}=p"), "got: {s}");
    }

    #[test]
    fn expanded_destructure() {
        let s = expanded("type pt{x:n;y:n}\nf p:pt>n;{x;y}=p;+x y");
        assert!(s.contains("{x;y} = p"), "got: {s}");
    }

    #[test]
    fn round_trip_destructure() {
        assert_round_trip("type pt{x:n;y:n}\nf p:pt>n;{x;y}=p;+x y");
    }

    // ── format_decl() public API + Decl::Use skip ────────────────────────────

    #[test]
    fn format_decl_function() {
        let prog = parse("f x:n>n;+x 1");
        let s = format_decl(&prog.declarations[0], FmtMode::Dense);
        assert!(s.contains("f x:n>n"), "got: {s}");
    }

    #[test]
    fn format_decl_skips_use_node() {
        use crate::ast::{Decl, Span};
        let use_decl = Decl::Use {
            path: "x.@".into(),
            only: None,
            alias: None,
            predicate: None,
            alt_path: None,
            reexport: false,
            lazy: false,
            span: Span::UNKNOWN,
        };
        let s = format_decl(&use_decl, FmtMode::Dense);
        assert!(s.is_empty(), "Use should produce no output, got: {s:?}");
    }

    #[test]
    fn format_decl_skips_error_node() {
        use crate::ast::{Decl, Span};
        let err_decl = Decl::Error {
            span: Span::UNKNOWN,
        };
        let s = format_decl(&err_decl, FmtMode::Dense);
        assert!(s.is_empty(), "Error should produce no output, got: {s:?}");
    }

    // ── fmt_type: Optional, Map, Sum, Fn coverage ────────────────────────────

    #[test]
    fn dense_optional_type() {
        let s = dense("f x:O n>O n;x");
        assert!(s.contains("O n"), "got: {s}");
    }

    #[test]
    fn dense_map_type() {
        let s = dense("f m:M t n>n;0");
        assert!(s.contains("M t n"), "got: {s}");
    }

    #[test]
    fn dense_sum_type() {
        let s = dense("f x:S a b>t;\"ok\"");
        assert!(s.contains("S a b"), "got: {s}");
    }

    #[test]
    fn dense_fn_type() {
        let s = dense("f cb:F n n>n;cb 1");
        assert!(s.contains("F n n"), "got: {s}");
    }

    // ── Dense guard with else_body (ternary) ─────────────────────────────────

    #[test]
    fn dense_guard_with_else() {
        let s = dense("f x:n>n;>x 0{x}{0}");
        // Ternary guard: cond{then}{else}
        assert!(s.contains("{x}{0}") || s.contains("{x}"), "got: {s}");
    }

    // ── Dense Break(None) ─────────────────────────────────────────────────────

    #[test]
    fn dense_brk_no_value() {
        let s = dense("f>n;wh true{brk};0");
        assert!(s.contains("brk"), "got: {s}");
    }

    // ── Expanded guard with else_body ─────────────────────────────────────────

    #[test]
    fn expanded_guard_with_else() {
        let s = expanded("f x:n>n;>x 0{x}{0}");
        // else body uses two separate `{}` blocks
        assert!(s.contains("} {\n"), "expected ternary else block, got: {s}");
    }

    // ── Expanded Break(None) ──────────────────────────────────────────────────

    #[test]
    fn expanded_brk_no_value() {
        let s = expanded("f>n;wh true{brk};0");
        assert!(s.contains("brk\n"), "got: {s}");
    }

    // ── Expanded UnaryOp::Not ─────────────────────────────────────────────────

    #[test]
    fn expanded_logical_not() {
        let s = expanded("f x:b>b;!x");
        // Expanded NOT adds a space: "! x"
        assert!(s.contains("! x") || s.contains("!x"), "got: {s}");
    }

    // ── Empty-fields Record (fmt_expr early return) ───────────────────────────

    #[test]
    fn fmt_type_str_bool_nil_fn() {
        // type_str() is the public API for fmt_type — exercises Bool, Nil, Fn
        assert_eq!(type_str(&Type::Bool), "b");
        assert_eq!(type_str(&Type::Any), "_");
        assert_eq!(
            type_str(&Type::Fn(vec![Type::Number], Box::new(Type::Text))),
            "F n t"
        );
    }

    // ── Pattern::TypeIs in match ──────────────────────────────────────────────

    #[test]
    fn dense_type_is_pattern() {
        let s = dense(r#"f x:n>t;?x{n v:"yes";_:"no"}"#);
        assert!(s.contains("n v"), "expected TypeIs pattern, got: {s}");
    }

    // ── BinOp: Divide, Equals, LessOrEqual ───────────────────────────────────

    #[test]
    fn dense_divide_op() {
        let s = dense("f x:n>n;/x 2");
        assert!(s.contains("/x 2"), "got: {s}");
    }

    #[test]
    fn dense_equals_op() {
        let s = dense("f x:n>b;=x 5");
        assert!(s.contains("=x 5"), "got: {s}");
    }

    #[test]
    fn dense_less_or_equal_op() {
        let s = dense("f x:n>b;<=x 10");
        assert!(s.contains("<=x 10"), "got: {s}");
    }

    // ── Record with no fields (L449) ────────────────────────────────────────

    #[test]
    fn fmt_record_no_fields() {
        // Directly construct an Expr::Record with no fields to exercise L449
        let expr = Expr::Record {
            type_name: "empty".to_string(),
            fields: vec![],
        };
        let s = fmt_expr(&expr, FmtMode::Dense);
        assert_eq!(
            s, "empty",
            "expected bare type name for empty record, got: {s}"
        );
    }

    // ── Ternary formatting (L463-464) ───────────────────────────────────────

    #[test]
    fn dense_ternary_prefix() {
        let s = dense("f x:n>n;?=x 0 10 20");
        assert!(s.contains("?=x 0 10 20"), "got: {s}");
    }

    // ── Literal::Nil formatting (L491) ──────────────────────────────────────

    #[test]
    fn dense_literal_nil() {
        let s = dense("f>O n;nil");
        assert!(s.contains("nil"), "got: {s}");
    }
}
