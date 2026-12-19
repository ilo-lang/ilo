//! Cross-engine dual-oracle verification for `ilo check --cross-engine`.
//!
//! Runs every shadow `test` block independently across:
//! - tree interpreter (`interp`)
//! - bytecode register VM (`vm`)
//! - Cranelift JIT (`jit`), when compiled with the `cranelift` feature and
//!   eligible (unrestricted caps, no `--max-steps`, no `#observe`, and no JIT
//!   `NotEligible`/`Panic` bailout)
//!
//! Compares exact pass/fail outcomes, returned `Value`s (including `~ok`/`^err`
//! wrappers, variants, records, lists, maps, and NaN), and runtime error tags
//! fail-closed. Any divergence emits `ILO-R703` (`engine-disagreement`) with a
//! structured JSON diff and refuses to mint a verification receipt.

use std::sync::Arc;

use crate::ast;
use crate::caps::Caps;
use crate::diagnostic::Diagnostic;
use crate::interpreter::{self, ObserveRecord, Value};
use crate::vm;

/// Normalized outcome of executing one shadow test call on a single engine.
#[derive(Debug, Clone)]
pub enum EngineOutcome {
    Value(Value),
    RuntimeError { code: String, message: String },
}

impl EngineOutcome {
    pub fn from_interp_result(res: Result<Value, interpreter::RuntimeError>) -> Self {
        match res {
            Ok(v) => EngineOutcome::Value(v),
            Err(e) => EngineOutcome::RuntimeError {
                code: e.code.to_string(),
                message: e.message,
            },
        }
    }

    pub fn from_vm_result(res: Result<Value, vm::VmRuntimeError>) -> Self {
        match res {
            Ok(v) => EngineOutcome::Value(v),
            Err(e) => Self::from_vm_runtime_error(&e),
        }
    }

    pub fn from_vm_runtime_error(e: &vm::VmRuntimeError) -> Self {
        let diag = Diagnostic::from(&e.error);
        let msg = e.error.to_string();
        // Normalize tree-bridge capability denial so VM and interpreter share
        // the exact `ILO-R019` error tag.
        let code = if matches!(e.error, vm::VmError::Runtime(_)) && msg.contains("ILO-CAP-001") {
            "ILO-R019".to_string()
        } else {
            diag.code.unwrap_or("ILO-R009").to_string()
        };
        EngineOutcome::RuntimeError { code, message: msg }
    }

    pub fn summary(&self) -> String {
        match self {
            EngineOutcome::Value(v) => format!("{v}"),
            EngineOutcome::RuntimeError { code, message } => format!("error[{code}]: {message}"),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            EngineOutcome::Value(v) => {
                let result_tag = match v {
                    Value::Ok(_) => Some("ok"),
                    Value::Err(_) => Some("err"),
                    _ => None,
                };
                let mut obj = serde_json::json!({
                    "kind": "value",
                    "type_tag": value_type_tag(v),
                    "display": format!("{v}"),
                    "value": v.to_json().unwrap_or_else(|_| serde_json::Value::String(format!("{v}"))),
                });
                if let Some(tag) = result_tag {
                    obj["result_tag"] = serde_json::Value::String(tag.to_string());
                }
                obj
            }
            EngineOutcome::RuntimeError { code, message } => serde_json::json!({
                "kind": "runtime_error",
                "code": code,
                "message": message,
            }),
        }
    }
}

fn value_type_tag(v: &Value) -> &'static str {
    match v {
        Value::Number(_) => "number",
        Value::Text(_) => "text",
        Value::Bool(_) => "bool",
        Value::Nil => "nil",
        Value::List(_) => "list",
        Value::Map(_) => "map",
        Value::Record { .. } => "record",
        Value::Ok(_) => "result_ok",
        Value::Err(_) => "result_err",
        Value::World { .. } => "world",
        Value::FnRef(_) => "fn_ref",
        Value::Closure { .. } => "closure",
        Value::Variant { .. } => "variant",
        Value::LazyStdinLines(_) => "lazy_stdin_lines",
        Value::LazyHttpLines(_) => "lazy_http_lines",
    }
}

/// Exact recursive value comparison across engines (treats NaN == NaN and
/// distinguishes all runtime tags including `~ok` vs `^err` and variant/record types).
pub fn values_equal_exact(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Nil, Value::Nil) => true,
        (Value::List(xs), Value::List(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| values_equal_exact(x, y))
        }
        (Value::Map(mx), Value::Map(my)) => {
            mx.len() == my.len()
                && mx
                    .iter()
                    .all(|(k, vx)| my.get(k).is_some_and(|vy| values_equal_exact(vx, vy)))
        }
        (
            Value::Record {
                type_name: ta,
                fields: fa,
            },
            Value::Record {
                type_name: tb,
                fields: fb,
            },
        ) => {
            ta == tb
                && fa.len() == fb.len()
                && fa
                    .iter()
                    .all(|(k, va)| fb.get(k).is_some_and(|vb| values_equal_exact(va, vb)))
        }
        (Value::Ok(x), Value::Ok(y)) => values_equal_exact(x, y),
        (Value::Err(x), Value::Err(y)) => values_equal_exact(x, y),
        (
            Value::World {
                net: n1,
                read: r1,
                write: w1,
                run: u1,
            },
            Value::World {
                net: n2,
                read: r2,
                write: w2,
                run: u2,
            },
        ) => n1 == n2 && r1 == r2 && w1 == w2 && u1 == u2,
        (Value::FnRef(x), Value::FnRef(y)) => x == y,
        (
            Value::Closure {
                fn_name: fa,
                captures: ca,
            },
            Value::Closure {
                fn_name: fb,
                captures: cb,
            },
        ) => {
            fa == fb
                && ca.len() == cb.len()
                && ca
                    .iter()
                    .zip(cb.iter())
                    .all(|(x, y)| values_equal_exact(x, y))
        }
        (
            Value::Variant {
                type_name: ta,
                tag: ga,
                payload: pa,
            },
            Value::Variant {
                type_name: tb,
                tag: gb,
                payload: pb,
            },
        ) => {
            ta == tb
                && ga == gb
                && match (pa, pb) {
                    (None, None) => true,
                    (Some(x), Some(y)) => values_equal_exact(x, y),
                    _ => false,
                }
        }
        _ => false,
    }
}

/// Fail-closed equality between two engine execution outcomes.
pub fn outcomes_equal(a: &EngineOutcome, b: &EngineOutcome) -> bool {
    match (a, b) {
        (EngineOutcome::Value(va), EngineOutcome::Value(vb)) => values_equal_exact(va, vb),
        (
            EngineOutcome::RuntimeError { code: ca, .. },
            EngineOutcome::RuntimeError { code: cb, .. },
        ) => ca == cb,
        _ => false,
    }
}

/// Structured engine divergence record emitted as `ILO-R703`.
#[derive(Debug, Clone)]
pub struct EngineDisagreement {
    pub test_name: String,
    pub fn_name: String,
    pub call_desc: String,
    pub baseline_engine: String,
    pub other_engine: String,
    pub baseline_outcome: EngineOutcome,
    pub other_outcome: EngineOutcome,
}

impl EngineDisagreement {
    pub fn to_diagnostic(&self) -> Diagnostic {
        let mut details = serde_json::json!({
            "kind": "engine-disagreement",
            "test": self.test_name,
            "fn": self.fn_name,
            "call": self.call_desc,
            "engines": [self.baseline_engine, self.other_engine],
        });
        details[&self.baseline_engine] = self.baseline_outcome.to_json();
        details[&self.other_engine] = self.other_outcome.to_json();

        Diagnostic::error(format!(
            "engine-disagreement in test '{}' ({}): {} returned {}, {} returned {}",
            self.test_name,
            self.call_desc,
            self.baseline_engine,
            self.baseline_outcome.summary(),
            self.other_engine,
            self.other_outcome.summary(),
        ))
        .with_code("ILO-R703")
        .with_note(format!(
            "{}: {}",
            self.baseline_engine,
            self.baseline_outcome.summary()
        ))
        .with_note(format!(
            "{}: {}",
            self.other_engine,
            self.other_outcome.summary()
        ))
        .with_details(details)
    }
}

/// Compare two engine outcomes for a single shadow test call.
#[allow(clippy::result_large_err)]
pub fn compare_outcomes(
    test_name: &str,
    fn_name: &str,
    call_desc: &str,
    baseline_engine: &str,
    baseline: &EngineOutcome,
    other_engine: &str,
    other: &EngineOutcome,
) -> Result<(), EngineDisagreement> {
    if outcomes_equal(baseline, other) {
        Ok(())
    } else {
        Err(EngineDisagreement {
            test_name: test_name.to_string(),
            fn_name: fn_name.to_string(),
            call_desc: call_desc.to_string(),
            baseline_engine: baseline_engine.to_string(),
            other_engine: other_engine.to_string(),
            baseline_outcome: baseline.clone(),
            other_outcome: other.clone(),
        })
    }
}

/// Aggregated result of running shadow tests under `ilo check --cross-engine`.
pub struct CrossEngineTestReport {
    pub tests_passed: usize,
    pub test_transcript: Vec<serde_json::Value>,
    pub engines_verified: Vec<String>,
    pub observations: Vec<ObserveRecord>,
    pub diagnostics: Vec<Diagnostic>,
    pub had_errors: bool,
}

fn literal_to_value(lit: &ast::Literal) -> Value {
    match lit {
        ast::Literal::Number(n) => Value::Number(*n),
        ast::Literal::Text(s) => Value::Text(Arc::new(s.clone())),
        ast::Literal::Bool(b) => Value::Bool(*b),
        ast::Literal::Nil => Value::Nil,
    }
}

fn format_literal(lit: &ast::Literal) -> String {
    match lit {
        ast::Literal::Number(n) => {
            if *n == (*n as i64) as f64 {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        ast::Literal::Text(s) => format!("\"{}\"", s),
        ast::Literal::Bool(b) => b.to_string(),
        ast::Literal::Nil => "nil".to_string(),
    }
}

/// Debug-build-only fault-injection helper for testing `ILO-R703` fail-closed
/// behavior end-to-end through the real `ilo` binary. Stripped completely from
/// release builds.
#[cfg(debug_assertions)]
fn maybe_inject_divergence(engine: &str, outcome: EngineOutcome) -> EngineOutcome {
    if std::env::var("ILO_TEST_INJECT_ENGINE_DIVERGENCE").as_deref() == Ok(engine) {
        match outcome {
            EngineOutcome::Value(Value::Number(n)) => EngineOutcome::Value(Value::Number(n + 1.0)),
            EngineOutcome::Value(Value::Bool(b)) => EngineOutcome::Value(Value::Bool(!b)),
            EngineOutcome::Value(Value::Text(s)) => {
                EngineOutcome::Value(Value::Text(Arc::new(format!("{s}!<diverged-{engine}>"))))
            }
            EngineOutcome::Value(Value::Err(_)) => {
                EngineOutcome::Value(Value::Ok(Box::new(Value::Number(0.0))))
            }
            _ => EngineOutcome::Value(Value::Text(Arc::new(format!("<diverged-{engine}>")))),
        }
    } else {
        outcome
    }
}

#[cfg(not(debug_assertions))]
#[inline]
fn maybe_inject_divergence(_engine: &str, outcome: EngineOutcome) -> EngineOutcome {
    outcome
}

/// Execute all shadow `test` blocks across `interp`, `vm`, and (when eligible)
/// Cranelift `jit`, failing closed with `ILO-R703` on any divergence.
pub fn run_cross_engine_shadow_tests(
    program: &ast::Program,
    source: &str,
    caps: Arc<Caps>,
) -> CrossEngineTestReport {
    let mut diagnostics = Vec::new();
    let mut observations = Vec::new();
    let mut test_transcript = Vec::new();
    let mut tests_passed: usize = 0;
    let mut had_errors = false;

    let compiled = match vm::compile(program) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!(
                "engine-disagreement: bytecode VM failed to compile program during --cross-engine check: {e}"
            );
            let details = serde_json::json!({
                "kind": "engine-disagreement",
                "stage": "compile",
                "engines": ["interp", "vm"],
                "interp": {"kind": "compile_ok"},
                "vm": {"kind": "compile_error", "error": e.to_string()},
            });
            diagnostics.push(
                Diagnostic::error(msg)
                    .with_code("ILO-R703")
                    .with_note(format!("vm compile error: {e}"))
                    .with_details(details),
            );
            return CrossEngineTestReport {
                tests_passed: 0,
                test_transcript,
                engines_verified: Vec::new(),
                observations,
                diagnostics,
                had_errors: true,
            };
        }
    };

    let step_cap = crate::runtime_guard::max_steps();
    let jit_allowed = cfg!(feature = "cranelift")
        && !caps.is_restricted()
        && step_cap == 0
        && !source.contains("#observe");
    let mut jit_ran_all = jit_allowed;
    let mut any_test_ran = false;

    for d in &program.declarations {
        let ast::Decl::Test {
            fn_name,
            assertions,
            ..
        } = d
        else {
            continue;
        };

        for assertion in assertions {
            any_test_ran = true;
            let (afn, args, is_err, expected_lit) = match assertion {
                ast::TestAssertion::Ok {
                    fn_name,
                    args,
                    expected,
                    ..
                } => (fn_name, args, false, expected),
                ast::TestAssertion::Err {
                    fn_name,
                    args,
                    expected_err,
                    ..
                } => (fn_name, args, true, expected_err),
            };

            let values: Vec<Value> = args.iter().map(literal_to_value).collect();
            let arg_desc: String = args
                .iter()
                .map(format_literal)
                .collect::<Vec<_>>()
                .join(" ");
            let call_desc = format!("{} {}", afn, arg_desc);

            // 1. Tree interpreter (`interp`)
            if step_cap > 0 {
                crate::runtime_guard::set_max_steps(step_cap);
            }
            interpreter::clear_observations();
            let interp_outcome = EngineOutcome::from_interp_result(interpreter::run_with_caps(
                program,
                Some(afn.as_str()),
                values.clone(),
                caps.clone(),
            ));
            observations.extend(interpreter::take_observations());

            // 2. Bytecode VM (`vm`)
            if step_cap > 0 {
                crate::runtime_guard::set_max_steps(step_cap);
            }
            interpreter::clear_observations();
            let vm_raw = EngineOutcome::from_vm_result(vm::run_with_caps(
                &compiled,
                Some(afn.as_str()),
                values.clone(),
                caps.clone(),
            ));
            let _ = interpreter::take_observations();
            let vm_outcome = maybe_inject_divergence("vm", vm_raw);

            let mut diverged = false;
            if let Err(dis) = compare_outcomes(
                fn_name,
                afn,
                &call_desc,
                "interp",
                &interp_outcome,
                "vm",
                &vm_outcome,
            ) {
                diagnostics.push(dis.to_diagnostic());
                had_errors = true;
                diverged = true;
            }

            // 3. Cranelift JIT (`jit`), when compiled and eligible.
            #[cfg(feature = "cranelift")]
            if jit_allowed {
                if let Some(func_idx) = compiled.func_names.iter().position(|n| n == afn) {
                    let chunk = &compiled.chunks[func_idx];
                    let nan_consts = &compiled.nan_constants[func_idx];
                    let nan_args: Vec<u64> = values
                        .iter()
                        .map(|v| vm::NanVal::from_value_with_program(v, &compiled.func_names).0)
                        .collect();
                    interpreter::clear_observations();
                    let jit_res = vm::jit_cranelift::compile_and_call(
                        chunk, nan_consts, &nan_args, &compiled,
                    );
                    let _ = interpreter::take_observations();
                    match jit_res {
                        Ok(result_bits) => {
                            let val =
                                vm::NanVal(result_bits).to_value_with_program(&compiled.func_names);
                            let jit_outcome =
                                maybe_inject_divergence("jit", EngineOutcome::Value(val));
                            if let Err(dis) = compare_outcomes(
                                fn_name,
                                afn,
                                &call_desc,
                                "interp",
                                &interp_outcome,
                                "jit",
                                &jit_outcome,
                            ) {
                                diagnostics.push(dis.to_diagnostic());
                                had_errors = true;
                                diverged = true;
                            }
                        }
                        Err(vm::jit_cranelift::JitCallError::Runtime(e)) => {
                            let jit_outcome = maybe_inject_divergence(
                                "jit",
                                EngineOutcome::from_vm_runtime_error(&e),
                            );
                            if let Err(dis) = compare_outcomes(
                                fn_name,
                                afn,
                                &call_desc,
                                "interp",
                                &interp_outcome,
                                "jit",
                                &jit_outcome,
                            ) {
                                diagnostics.push(dis.to_diagnostic());
                                had_errors = true;
                                diverged = true;
                            }
                        }
                        Err(vm::jit_cranelift::JitCallError::NotEligible)
                        | Err(vm::jit_cranelift::JitCallError::Panic { .. }) => {
                            jit_ran_all = false;
                        }
                    }
                } else {
                    jit_ran_all = false;
                }
            }

            if diverged {
                continue;
            }

            // 4. Evaluate the shadow test assertion on the agreed outcome.
            match &interp_outcome {
                EngineOutcome::Value(result) => {
                    if is_err {
                        match result {
                            Value::Err(inner) => {
                                let exp_val = literal_to_value(expected_lit);
                                if !values_equal_exact(inner.as_ref(), &exp_val) {
                                    diagnostics.push(
                                        Diagnostic::error(format!(
                                            "test '{}': {} returned ^{}, expected ^{}",
                                            fn_name, call_desc, inner, exp_val
                                        ))
                                        .with_code("ILO-T050"),
                                    );
                                    had_errors = true;
                                } else {
                                    tests_passed += 1;
                                    test_transcript.push(serde_json::json!({
                                        "test": fn_name,
                                        "fn": afn,
                                        "args": arg_desc,
                                        "kind": "err",
                                        "expected": format_literal(expected_lit),
                                    }));
                                }
                            }
                            _ => {
                                diagnostics.push(
                                    Diagnostic::error(format!(
                                        "test '{}': expected error ^{} but got {}",
                                        fn_name,
                                        format_literal(expected_lit),
                                        result
                                    ))
                                    .with_code("ILO-T050"),
                                );
                                had_errors = true;
                            }
                        }
                    } else {
                        let exp_val = literal_to_value(expected_lit);
                        let actual_val = match result {
                            Value::Ok(inner) => inner.as_ref(),
                            other => other,
                        };
                        if !values_equal_exact(actual_val, &exp_val) {
                            diagnostics.push(
                                Diagnostic::error(format!(
                                    "test '{}': {} returned {}, expected {}",
                                    fn_name, call_desc, result, exp_val
                                ))
                                .with_code("ILO-T050"),
                            );
                            had_errors = true;
                        } else {
                            tests_passed += 1;
                            test_transcript.push(serde_json::json!({
                                "test": fn_name,
                                "fn": afn,
                                "args": arg_desc,
                                "kind": "ok",
                                "expected": format_literal(expected_lit),
                            }));
                        }
                    }
                }
                EngineOutcome::RuntimeError { message, .. } => {
                    diagnostics.push(
                        Diagnostic::error(format!(
                            "test '{}': {} evaluation error: {}",
                            fn_name, call_desc, message
                        ))
                        .with_code("ILO-T050"),
                    );
                    had_errors = true;
                }
            }
        }
    }

    let engines_verified = if had_errors {
        Vec::new()
    } else {
        let mut engines = vec!["interp".to_string(), "vm".to_string()];
        if any_test_ran && jit_ran_all {
            engines.push("jit".to_string());
        }
        engines
    };

    CrossEngineTestReport {
        tests_passed,
        test_transcript,
        engines_verified,
        observations,
        diagnostics,
        had_errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_outcomes_detects_value_mismatch() {
        let a = EngineOutcome::Value(Value::Number(5.0));
        let b = EngineOutcome::Value(Value::Number(6.0));
        let dis = compare_outcomes("add", "add", "add 2 3", "interp", &a, "vm", &b).unwrap_err();
        let diag = dis.to_diagnostic();
        assert_eq!(diag.code, Some("ILO-R703"));
        assert!(diag.message.contains("engine-disagreement"));
        assert!(diag.message.contains("add"));
        let details = diag.details.expect("structured details present");
        assert_eq!(details["kind"], "engine-disagreement");
        assert_eq!(details["test"], "add");
        assert_eq!(details["interp"]["value"], 5);
        assert_eq!(details["vm"]["value"], 6);
    }

    #[test]
    fn compare_outcomes_detects_ok_vs_err_and_error_tag_mismatch() {
        let ok_v = EngineOutcome::Value(Value::Ok(Box::new(Value::Number(1.0))));
        let err_v = EngineOutcome::Value(Value::Err(Box::new(Value::Number(1.0))));
        assert!(compare_outcomes("f", "f", "f 1", "interp", &ok_v, "vm", &err_v).is_err());

        let r1 = EngineOutcome::RuntimeError {
            code: "ILO-R003".into(),
            message: "div zero".into(),
        };
        let r2 = EngineOutcome::RuntimeError {
            code: "ILO-R004".into(),
            message: "type mismatch".into(),
        };
        assert!(compare_outcomes("f", "f", "f 0", "interp", &r1, "vm", &r2).is_err());

        let r1_same = EngineOutcome::RuntimeError {
            code: "ILO-R003".into(),
            message: "division by zero".into(),
        };
        assert!(compare_outcomes("f", "f", "f 0", "interp", &r1, "vm", &r1_same).is_ok());
    }

    #[test]
    fn values_equal_exact_handles_nan() {
        assert!(values_equal_exact(
            &Value::Number(f64::NAN),
            &Value::Number(f64::NAN)
        ));
    }
}
