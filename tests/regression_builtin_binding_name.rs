// Regression: binding a local variable whose name matches a builtin (e.g.
// `flat=5;flat`, `map=5`, `len=5`) is allowed in value position (shadowing the
// builtin cleanly across tree, VM, and Cranelift JIT without mis-dispatching
// to a misleading ILO-T006 arity error), while reserved keywords like `fld`
// remain rejected with ILO-P011.

use std::process::Command;

fn ilo() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ilo"))
}

fn run(engine: &str, src: &str, entry: &str) -> (bool, String, String) {
    let out = ilo()
        .args([src, engine, entry])
        .output()
        .expect("failed to run ilo");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// Top-level (`parse_decl`) script-mode binding form: `name=expr` outside any function.
fn check_top_level_binding(engine: &str, name: &str) {
    let src = format!("{name}=5\n{name}");
    let (ok, stdout, stderr) = run(engine, &src, "main");
    assert!(
        ok,
        "engine={engine} name={name}: expected top-level value binding `{name}=5` to succeed, stderr={stderr}"
    );
    assert!(
        stdout.contains("5"),
        "engine={engine} name={name}: expected 5, got stdout={stdout}"
    );
}

// In-function (`parse_stmt`) binding form: `name=expr` inside a function body.
fn check_in_fn_binding(engine: &str, name: &str) {
    let src = format!("main>n;{name}=5;{name}");
    let (ok, stdout, stderr) = run(engine, &src, "main");
    assert!(
        ok,
        "engine={engine} name={name}: expected in-fn value binding `{name}=5;{name}` to succeed without ILO-T006, stderr={stderr}"
    );
    assert!(
        stdout.contains("5"),
        "engine={engine} name={name}: expected 5, got stdout={stdout}"
    );
}

// Builtin names a persona is likely to reach for as a local-binding name.
const BINDING_NAMES: &[&str] = &[
    "flat", "frq", "map", "flt", "cat", "len", "hd", "tl", "at", "ord", "srt", "sum",
];

#[test]
fn builtin_binding_rejected_in_fn_tree() {
    for name in BINDING_NAMES {
        check_in_fn_binding("--vm", name);
    }
}

#[test]
fn builtin_binding_rejected_in_fn_vm() {
    for name in BINDING_NAMES {
        check_in_fn_binding("--vm", name);
    }
}

#[test]
#[cfg(feature = "cranelift")]
fn builtin_binding_rejected_in_fn_cranelift() {
    for name in BINDING_NAMES {
        check_in_fn_binding("--jit", name);
    }
}

#[test]
fn builtin_binding_rejected_top_level_tree() {
    for name in BINDING_NAMES {
        check_top_level_binding("--vm", name);
    }
}

#[test]
fn builtin_binding_rejected_top_level_vm() {
    for name in BINDING_NAMES {
        check_top_level_binding("--vm", name);
    }
}

#[test]
#[cfg(feature = "cranelift")]
fn builtin_binding_rejected_top_level_cranelift() {
    for name in BINDING_NAMES {
        check_top_level_binding("--jit", name);
    }
}

// The exact pdf-analyst rerun3 repro: `flat=5;flat` must bind and read the
// local value cleanly without surfacing `ILO-T006 arity mismatch`.
const FLAT_REPRO: &str = "main>n;flat=5;flat";

fn check_flat_repro(engine: &str) {
    let (ok, stdout, stderr) = run(engine, FLAT_REPRO, "main");
    assert!(
        ok,
        "engine={engine}: expected shadowed local `flat` to compile and run, stderr={stderr}"
    );
    assert!(
        !stderr.contains("ILO-T006"),
        "engine={engine}: shadowed local must not emit ILO-T006, stderr={stderr}"
    );
    assert!(
        stdout.contains("5"),
        "engine={engine}: expected 5, got stdout={stdout}"
    );
}

#[test]
fn flat_repro_tree() {
    check_flat_repro("--vm");
}

#[test]
fn flat_repro_vm() {
    check_flat_repro("--vm");
}

#[test]
#[cfg(feature = "cranelift")]
fn flat_repro_cranelift() {
    check_flat_repro("--jit");
}

// Sanity: the more-specific `fld` message from the earlier fix still fires
// (and still mentions the fold builtin specifically).
fn check_fld_keeps_specific_message(engine: &str) {
    let (ok, _stdout, stderr) = run(engine, "main>n;fld=5;fld", "main");
    assert!(!ok, "engine={engine}: expected parse failure");
    assert!(
        stderr.contains("ILO-P011"),
        "engine={engine}: missing ILO-P011, stderr={stderr}"
    );
    assert!(
        stderr.contains("`fld` is reserved for the fold builtin"),
        "engine={engine}: expected fld-specific message, stderr={stderr}"
    );
}

#[test]
fn fld_specific_message_preserved_tree() {
    check_fld_keeps_specific_message("--vm");
}

#[test]
fn fld_specific_message_preserved_vm() {
    check_fld_keeps_specific_message("--vm");
}

#[test]
#[cfg(feature = "cranelift")]
fn fld_specific_message_preserved_cranelift() {
    check_fld_keeps_specific_message("--jit");
}

// Sanity: renaming to a non-builtin name works on every engine. The hint
// the new ILO-P011 produces points to `myflat` / `flatv` style names, so
// that path must actually compile and run.
fn check_renamed_binding_works(engine: &str) {
    let out = ilo()
        .args(["main>n;myflat=5;myflat", engine, "main"])
        .output()
        .expect("failed to run ilo");
    assert!(
        out.status.success(),
        "engine={engine}: rename should compile, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("5"),
        "engine={engine}: expected 5, got: {stdout}"
    );
}

#[test]
fn rename_workaround_binding_tree() {
    check_renamed_binding_works("--vm");
}

#[test]
fn rename_workaround_binding_vm() {
    check_renamed_binding_works("--vm");
}

#[test]
#[cfg(feature = "cranelift")]
fn rename_workaround_binding_cranelift() {
    check_renamed_binding_works("--jit");
}
