// build.rs — keeps `ai.txt` synced strictly from `compact-spec.md` (<= 3,000 tokens).
//
// Previously `build.rs` regenerated `ai.txt` from the full 196 KB `SPEC.md`,
// causing `ai.txt` / `ilo -ai` to regress to ~52,000 tokens. `SPEC.md` remains
// available via `ilo help lang`, while `ai.txt` / `ilo -ai` / `ilo help ai` now
// strictly mirrors `compact-spec.md` under a hard <= 3,000-token budget.

fn main() {
    println!("cargo:rerun-if-changed=compact-spec.md");
    let compact = std::fs::read_to_string("compact-spec.md")
        .expect("compact-spec.md not found");

    // Hard build-time guardrail: refuse to silently regress `ai.txt` past 12 KB
    // (~3,000 cl100k tokens; exact cl100k_base count is also enforced in tests).
    assert!(
        compact.len() <= 12_000,
        "compact-spec.md exceeded 12 KB hard cap ({} bytes); keep ai.txt <= 3,000 tokens",
        compact.len()
    );

    let tracked_path = std::path::Path::new("ai.txt");
    let needs_write = match std::fs::read_to_string(tracked_path) {
        Ok(existing) => existing != compact,
        Err(_) => true,
    };
    if needs_write {
        std::fs::write(tracked_path, &compact).expect("failed to write ai.txt");
    }
}
