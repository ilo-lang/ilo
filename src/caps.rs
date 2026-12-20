/// CLI capability flags — Deno-style operator sandbox.
///
/// When any `--allow-*` flag is present the policy switches from permissive
/// (the default, matching pre-0.13 behaviour) to restrictive: every IO
/// builtin checks whether the target host/path/command falls inside the
/// caller-supplied allowlist before executing. An empty allowlist (`""`)
/// means *no* targets are permitted; `"*"` means all targets are permitted.
///
/// # Default behaviour
///
/// `Caps::default()` returns `Caps::Permissive`, which **never** blocks.
/// This preserves full backwards compatibility: scripts that do not pass any
/// `--allow-*` flags continue to run without restriction.
///
/// # Example
///
/// ```
/// use ilo::caps::{Caps, Policy};
///
/// // Block all network access
/// let caps = Caps::Restricted {
///     net:   Policy::List(vec![]),
///     read:  Policy::All,
///     write: Policy::All,
///     run:   Policy::All,
///     env:   Policy::All,
/// };
/// assert!(caps.check_net("evil.example").is_err());
/// assert!(caps.check_net("good.example").is_err()); // still blocked — list is empty
/// ```
/// Allowlist policy for a single capability dimension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Policy {
    /// No restriction — all targets are allowed (the legacy default).
    All,
    /// Only targets in this list are permitted.  An empty list blocks everything.
    List(Vec<String>),
}

/// Per-process capability set derived from `--sandbox` and `--allow-*` CLI flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Caps {
    /// No `--sandbox` or `--allow-*` flags were passed; all IO is permitted (legacy behaviour).
    #[default]
    Permissive,
    /// Legacy per-dimension restriction (kept for programmatic / test compatibility).
    Restricted {
        net: Policy,
        read: Policy,
        write: Policy,
        run: Policy,
        /// Controls access to environment variables via `env` / `env-or` / `env-all`.
        env: Policy,
    },
    /// Fail-closed capability sandbox (`--sandbox` or any `--allow-*` CLI flag).
    /// Every capability dimension starts at deny-all (`Policy::List(vec![])`) and
    /// only explicitly declared allowlists are permitted.
    Sandbox {
        net: Policy,
        read: Policy,
        write: Policy,
        run: Policy,
        env: Policy,
        io: Policy,
    },
}

// ── Thread-local active capability policy (propagates into VM/JIT tree-bridge) ──

std::thread_local! {
    static ACTIVE_CAPS: std::cell::RefCell<std::sync::Arc<Caps>> =
        std::cell::RefCell::new(std::sync::Arc::new(Caps::Permissive));
}

/// RAII guard restoring the previous thread-local capability set on drop.
pub struct ActiveCapsGuard {
    prev: std::sync::Arc<Caps>,
}

impl Drop for ActiveCapsGuard {
    fn drop(&mut self) {
        ACTIVE_CAPS.with(|cell| {
            *cell.borrow_mut() = self.prev.clone();
        });
    }
}

/// Install `caps` as the active capability set on the current thread until the
/// returned guard is dropped. Ensures VM/JIT tree-bridge builtin calls inherit
/// the caller's active sandbox policy with zero bypass gaps.
pub fn enter_active_caps(caps: std::sync::Arc<Caps>) -> ActiveCapsGuard {
    let prev = ACTIVE_CAPS.with(|cell| {
        let mut r = cell.borrow_mut();
        let old = r.clone();
        *r = caps;
        old
    });
    ActiveCapsGuard { prev }
}

/// Return the currently active thread-local capability policy.
pub fn active_caps() -> std::sync::Arc<Caps> {
    ACTIVE_CAPS.with(|cell| cell.borrow().clone())
}

fn merge_policies(a: Option<Policy>, b: Option<Policy>) -> Policy {
    match (a, b) {
        (None, None) => Policy::List(vec![]),
        (Some(p), None) | (None, Some(p)) => p,
        (Some(Policy::All), _) | (_, Some(Policy::All)) => Policy::All,
        (Some(Policy::List(mut xs)), Some(Policy::List(ys))) => {
            for y in ys {
                if !xs.contains(&y) {
                    xs.push(y);
                }
            }
            Policy::List(xs)
        }
    }
}

fn policy_to_json(p: &Policy) -> serde_json::Value {
    match p {
        Policy::All => serde_json::Value::String("*".to_string()),
        Policy::List(items) => {
            let mut sorted = items.clone();
            sorted.sort();
            sorted.dedup();
            serde_json::json!(sorted)
        }
    }
}

impl Caps {
    /// Parse a comma-separated `--allow-*` value.
    ///
    /// `"*"` or `"all"` → `Policy::All`.
    /// `""` → `Policy::List([])` (block everything).
    /// `"a,b,c"` → `Policy::List(["a","b","c"])`.
    pub fn parse_allow(val: &str) -> Policy {
        let trimmed = val.trim();
        if trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
            return Policy::All;
        }
        let items: Vec<String> = if trimmed.is_empty() {
            vec![]
        } else {
            trimmed
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        };
        Policy::List(items)
    }

    /// Parse a comma-separated list of directories for `--ro-dir` / `--rw-dir`,
    /// canonicalizing each entry via `normalize_path_for_caps`. Refuses wildcard
    /// `*` / `all` so directory flags remain strictly directory-scoped.
    pub fn parse_canonical_dirs(val: &str) -> Policy {
        let trimmed = val.trim();
        if trimmed.is_empty() || trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
            return Policy::List(vec![]);
        }
        let items: Vec<String> = trimmed
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*" && !s.eq_ignore_ascii_case("all"))
            .filter_map(|s| {
                normalize_path_for_caps(s).map(|p| p.to_string_lossy().into_owned())
            })
            .collect();
        Policy::List(items)
    }

    /// Build a fail-closed capability policy from CLI `--sandbox` and `--allow-*` flags.
    ///
    /// - If `sandbox == false` and NO `--allow-*` flag is passed, returns `Caps::Permissive`
    ///   (legacy unrestricted default).
    /// - As soon as `sandbox == true` OR ANY `--allow-*` flag is passed, switches to
    ///   fail-closed `Caps::Sandbox`: every unmentioned dimension defaults to deny-all
    ///   (`Policy::List(vec![])`), and only explicitly declared capabilities are permitted.
    #[allow(clippy::too_many_arguments)]
    pub fn from_cli_flags(
        sandbox: bool,
        allow_http: Option<&str>,
        allow_fs: Option<&str>,
        allow_net: Option<&str>,
        allow_io: Option<&str>,
        allow_env: Option<&str>,
        allow_read: Option<&str>,
        allow_write: Option<&str>,
        allow_run: Option<&str>,
    ) -> std::sync::Arc<Self> {
        Self::from_cli_flags_with_dirs(
            sandbox,
            allow_http,
            allow_fs,
            allow_net,
            allow_io,
            allow_env,
            allow_read,
            allow_write,
            allow_run,
            None,
            None,
        )
    }

    /// Extended builder supporting canonicalized directory flags (`--ro-dir`, `--rw-dir`).
    #[allow(clippy::too_many_arguments)]
    pub fn from_cli_flags_with_dirs(
        sandbox: bool,
        allow_http: Option<&str>,
        allow_fs: Option<&str>,
        allow_net: Option<&str>,
        allow_io: Option<&str>,
        allow_env: Option<&str>,
        allow_read: Option<&str>,
        allow_write: Option<&str>,
        allow_run: Option<&str>,
        ro_dir: Option<&str>,
        rw_dir: Option<&str>,
    ) -> std::sync::Arc<Self> {
        let any = sandbox
            || allow_http.is_some()
            || allow_fs.is_some()
            || allow_net.is_some()
            || allow_io.is_some()
            || allow_env.is_some()
            || allow_read.is_some()
            || allow_write.is_some()
            || allow_run.is_some()
            || ro_dir.is_some()
            || rw_dir.is_some();
        if !any {
            return std::sync::Arc::new(Caps::Permissive);
        }
        let fs_pol = allow_fs.map(Caps::parse_allow);
        let ro_pol = ro_dir.map(Caps::parse_canonical_dirs);
        let rw_pol = rw_dir.map(Caps::parse_canonical_dirs);
        let net = merge_policies(
            allow_net.map(Caps::parse_allow),
            allow_http.map(Caps::parse_allow),
        );
        let read_base = merge_policies(fs_pol.clone(), allow_read.map(Caps::parse_allow));
        let read_dirs = merge_policies(ro_pol, rw_pol.clone());
        let read = merge_policies(Some(read_base), Some(read_dirs));
        let write_base = merge_policies(fs_pol, allow_write.map(Caps::parse_allow));
        let write = merge_policies(Some(write_base), rw_pol);
        let run = allow_run
            .map(Caps::parse_allow)
            .unwrap_or_else(|| Policy::List(vec![]));
        let env = allow_env
            .map(Caps::parse_allow)
            .unwrap_or_else(|| Policy::List(vec![]));
        let io = allow_io
            .map(Caps::parse_allow)
            .unwrap_or_else(|| Policy::List(vec![]));
        std::sync::Arc::new(Caps::Sandbox {
            net,
            read,
            write,
            run,
            env,
            io,
        })
    }

    /// True if any restriction/sandbox policy is active.
    pub fn is_restricted(&self) -> bool {
        !matches!(self, Caps::Permissive)
    }

    /// Canonical JSON summary of this capability policy (used for receipt `policy_digest`).
    pub fn policy_json(&self) -> serde_json::Value {
        match self {
            Caps::Permissive => serde_json::json!({ "mode": "permissive" }),
            Caps::Restricted {
                net,
                read,
                write,
                run,
                env,
            } => serde_json::json!({
                "mode": "restricted",
                "env": policy_to_json(env),
                "net": policy_to_json(net),
                "read": policy_to_json(read),
                "run": policy_to_json(run),
                "write": policy_to_json(write),
            }),
            Caps::Sandbox {
                net,
                read,
                write,
                run,
                env,
                io,
            } => serde_json::json!({
                "mode": "sandbox",
                "env": policy_to_json(env),
                "io": policy_to_json(io),
                "net": policy_to_json(net),
                "read": policy_to_json(read),
                "run": policy_to_json(run),
                "write": policy_to_json(write),
            }),
        }
    }

    // ── Check helpers ─────────────────────────────────────────────────────────

    /// Returns `Ok(())` if a network/HTTP request to `url` is allowed, or an
    /// `Err` with a human-readable policy message.
    pub fn check_net(&self, url: &str) -> Result<(), String> {
        let net = match self {
            Caps::Permissive => return Ok(()),
            Caps::Restricted { net, .. } | Caps::Sandbox { net, .. } => net,
        };
        match net {
            Policy::All => Ok(()),
            Policy::List(allowed) => {
                let authority = extract_authority(url);
                let host = extract_host(url);
                if host.is_empty() {
                    return Err(format!(
                        "ILO-CAP-001 blocked by --allow-net/--allow-http policy: empty host in url={url}"
                    ));
                }
                if allowed
                    .iter()
                    .any(|h| host_or_authority_matches(h, host, authority))
                {
                    Ok(())
                } else {
                    Err(format!(
                        "ILO-CAP-001 blocked by --allow-net/--allow-http policy: host={host} is not in the allowlist"
                    ))
                }
            }
        }
    }

    /// Returns `Ok(())` if reading `path` is allowed.
    pub fn check_read(&self, path: &str) -> Result<(), String> {
        let read = match self {
            Caps::Permissive => return Ok(()),
            Caps::Restricted { read, .. } | Caps::Sandbox { read, .. } => read,
        };
        match read {
            Policy::All => Ok(()),
            Policy::List(allowed) => {
                if allowed.iter().any(|prefix| path_matches(prefix, path)) {
                    Ok(())
                } else {
                    Err(format!(
                        "ILO-CAP-001 blocked by --allow-read/--allow-fs policy: path={path} is not in the allowlist"
                    ))
                }
            }
        }
    }

    /// Returns `Ok(())` if writing `path` is allowed.
    pub fn check_write(&self, path: &str) -> Result<(), String> {
        let write = match self {
            Caps::Permissive => return Ok(()),
            Caps::Restricted { write, .. } | Caps::Sandbox { write, .. } => write,
        };
        match write {
            Policy::All => Ok(()),
            Policy::List(allowed) => {
                if allowed.iter().any(|prefix| path_matches(prefix, path)) {
                    Ok(())
                } else {
                    Err(format!(
                        "ILO-CAP-001 blocked by --allow-write/--allow-fs policy: path={path} is not in the allowlist"
                    ))
                }
            }
        }
    }

    /// Returns `Ok(())` if executing `cmd` is allowed.
    pub fn check_run(&self, cmd: &str) -> Result<(), String> {
        let run = match self {
            Caps::Permissive => return Ok(()),
            Caps::Restricted { run, .. } | Caps::Sandbox { run, .. } => run,
        };
        match run {
            Policy::All => Ok(()),
            Policy::List(allowed) => {
                // Basename comparison: if `cmd` is `/usr/bin/ls`, also check `ls`.
                let base = cmd.rsplit('/').next().unwrap_or(cmd);
                if allowed.iter().any(|c| c == cmd || c == base) {
                    Ok(())
                } else {
                    Err(format!(
                        "ILO-CAP-001 blocked by --allow-run policy: cmd={cmd} is not in the allowlist"
                    ))
                }
            }
        }
    }

    /// Returns `Ok(())` if reading environment variable `name` is allowed.
    ///
    /// For `env-all` (no specific name), pass `"*"` — the list policy blocks
    /// the bulk snapshot unless the allowlist explicitly contains `"*"`.
    pub fn check_env(&self, name: &str) -> Result<(), String> {
        let env = match self {
            Caps::Permissive => return Ok(()),
            Caps::Restricted { env, .. } | Caps::Sandbox { env, .. } => env,
        };
        match env {
            Policy::All => Ok(()),
            Policy::List(allowed) => {
                if allowed.iter().any(|n| n == name) {
                    Ok(())
                } else {
                    Err(format!(
                        "ILO-CAP-001 blocked by --allow-env policy: var={name} is not in the allowlist"
                    ))
                }
            }
        }
    }

    /// Returns `Ok(())` if interactive/stdin I/O (`target`, e.g. `"stdin"`) is allowed.
    pub fn check_io(&self, target: &str) -> Result<(), String> {
        let io = match self {
            Caps::Permissive | Caps::Restricted { .. } => return Ok(()),
            Caps::Sandbox { io, .. } => io,
        };
        match io {
            Policy::All => Ok(()),
            Policy::List(allowed) => {
                if allowed.iter().any(|t| t == target || t == "*") {
                    Ok(())
                } else {
                    Err(format!(
                        "ILO-CAP-001 blocked by --allow-io policy: target={target} is not in the allowlist"
                    ))
                }
            }
        }
    }

    /// Returns `Ok(())` if background thread spawning (`spawn`) is permitted.
    ///
    /// In fail-closed `Caps::Sandbox` mode, spawning detached OS threads is denied
    /// because background threads escape single-turn step accounting and deterministic
    /// sandbox teardown.
    pub fn check_spawn(&self) -> Result<(), String> {
        match self {
            Caps::Sandbox { .. } => Err(
                "ILO-CAP-001 blocked by --sandbox policy: background `spawn` is not permitted in sandbox mode"
                    .to_string(),
            ),
            Caps::Permissive | Caps::Restricted { .. } => Ok(()),
        }
    }
}

/// Send an HTTP request via `minreq` with capability-checked redirect following.
///
/// When `caps.is_restricted()` is true, implicit redirects inside `minreq` are
/// disabled (`max_redirects = 0`) and every `301`/`302`/`303`/`307`/`308` hop is
/// explicitly checked against `caps.check_net(&next_url)` before following.
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
pub fn send_http_checked<F>(
    caps: &Caps,
    initial_url: &str,
    mut build_req: F,
) -> Result<minreq::Response, String>
where
    F: FnMut(&str, bool) -> minreq::Request,
{
    caps.check_net(initial_url)?;
    if !caps.is_restricted() {
        return build_req(initial_url, false)
            .send()
            .map_err(|e| e.to_string());
    }

    const MAX_HOPS: usize = 10;
    let mut current_url = initial_url.to_string();
    let mut force_get = false;
    for _ in 0..=MAX_HOPS {
        caps.check_net(&current_url)?;
        let resp = build_req(&current_url, force_get)
            .with_max_redirects(0)
            .send()
            .map_err(|e| e.to_string())?;
        if matches!(resp.status_code, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.trim().to_string())
            else {
                return Ok(resp);
            };
            let next_url = resolve_redirect_url(&current_url, &loc)?;
            caps.check_net(&next_url)?;
            if resp.status_code == 303 {
                force_get = true;
            }
            current_url = next_url;
            continue;
        }
        return Ok(resp);
    }
    Err("ILO-CAP-001 blocked: too many HTTP redirects (>10)".to_string())
}

#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
fn resolve_redirect_url(base_url: &str, location: &str) -> Result<String, String> {
    if location.starts_with("http://") || location.starts_with("https://") {
        return Ok(location.to_string());
    }
    let (scheme, rest) = if let Some(r) = base_url.strip_prefix("https://") {
        ("https://", r)
    } else if let Some(r) = base_url.strip_prefix("http://") {
        ("http://", r)
    } else {
        return Err(format!("invalid redirect base URL: {base_url}"));
    };
    if let Some(proto_rel) = location.strip_prefix("//") {
        return Ok(format!("{scheme}{proto_rel}"));
    }
    let origin = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if location.starts_with('/') {
        Ok(format!("{scheme}{origin}{location}"))
    } else {
        Ok(format!("{scheme}{origin}/{location}"))
    }
}

// ── Internal helpers ──────────────────────────────────────────────────────────

/// Extract the authority (`host[:port]`) from a URL string, stripping scheme,
/// `userinfo@`, and path/query/fragment.
fn extract_authority(url: &str) -> &str {
    let rest = if let Some(s) = url.strip_prefix("https://") {
        s
    } else if let Some(s) = url.strip_prefix("http://") {
        s
    } else {
        url
    };
    let raw_auth = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    // Strip any `user:pass@` prefix (take the last `@` to defeat `a@b@evil.com`).
    raw_auth.rsplit('@').next().unwrap_or(raw_auth)
}

/// Extract the host portion from a URL string.
///
/// Strips the scheme (`https://`, `http://`), `userinfo@`, `:port`, and
/// path/query/fragment. Handles bracketed IPv6 literals like `[::1]:8080`.
fn extract_host(url: &str) -> &str {
    let auth = extract_authority(url);
    if let Some(after_open) = auth.strip_prefix('[') {
        // Bracketed IPv6: `[::1]` or `[::1]:8080`
        if let Some(end) = after_open.find(']') {
            return &after_open[..end];
        }
        return after_open;
    }
    // Strip trailing `:port` if there is a single colon.
    if let Some((h, port)) = auth.rsplit_once(':')
        && !h.contains(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return h;
    }
    auth
}

/// True if `pattern` matches `host` or `authority` (case-insensitive).
///
/// If `pattern` pins a `:port` (e.g. `127.0.0.1:8080`), matches against `authority`.
/// Otherwise matches against `host`, supporting leading `*.` wildcards.
fn host_or_authority_matches(pattern: &str, host: &str, authority: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    // Check if pattern pins a port (`host:port` or `[::1]:port`).
    let pat_has_port = if let Some(after_open) = pat.strip_prefix('[') {
        after_open
            .find("]:")
            .is_some_and(|i| !after_open[i + 2..].is_empty())
    } else {
        pat.rsplit_once(':').is_some_and(|(h, p)| {
            !h.contains(':') && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())
        })
    };
    if pat_has_port {
        return pat.eq_ignore_ascii_case(authority);
    }
    host_matches(pat, host)
}

/// True if `pattern` matches `host` (case-insensitive).
///
/// Supports a leading `*.` wildcard (e.g. `*.example.com` matches
/// `api.example.com` and `example.com`). Exact match is always tried first.
fn host_matches(pattern: &str, host: &str) -> bool {
    if pattern.eq_ignore_ascii_case(host) {
        return true;
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        let h = host.to_ascii_lowercase();
        let s = suffix.to_ascii_lowercase();
        return h == s || h.ends_with(&format!(".{s}"));
    }
    false
}

/// Normalize a path lexically (resolving `.` and `..` against CWD if relative)
/// and canonicalize its deepest existing ancestor so symlinks cannot escape an
/// allowed directory root.
fn normalize_path_for_caps(raw: &str) -> Option<std::path::PathBuf> {
    use std::path::{Component, Path};

    if raw.is_empty() {
        return None;
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(p)
    };

    // Pass 1: lexical normalization to collapse `..` and `.` before probing disk.
    let lexical = lexically_normalize(&abs);

    // Pass 2: walk up to the deepest existing ancestor and canonicalize symlinks.
    let mut probe = lexical.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let resolved = loop {
        if let Ok(canon) = std::fs::canonicalize(probe) {
            let mut full = canon;
            for seg in tail.into_iter().rev() {
                full.push(seg);
            }
            break lexically_normalize(&full);
        }
        match (probe.parent(), probe.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                probe = parent;
            }
            _ => break lexical,
        }
    };
    // Reject any residual `..` component.
    if resolved
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    Some(resolved)
}

fn lexically_normalize(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// True if `prefix` is a canonical directory/file prefix of `path`.
///
/// Empty prefix blocks everything. Resolves relative paths, collapses `..`, and
/// canonicalizes symlinks on the deepest existing ancestor so neither
/// `/tmp/../etc/passwd` nor a symlink inside `/tmp` pointing outside can escape.
fn path_matches(prefix: &str, path: &str) -> bool {
    let Some(norm_prefix) = normalize_path_for_caps(prefix) else {
        return false;
    };
    let Some(norm_path) = normalize_path_for_caps(path) else {
        return false;
    };
    norm_path == norm_prefix || norm_path.starts_with(&norm_prefix)
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_allow ───────────────────────────────────────────────────────────

    #[test]
    fn parse_star_is_all() {
        assert_eq!(Caps::parse_allow("*"), Policy::All);
    }

    #[test]
    fn parse_all_word_is_all() {
        assert_eq!(Caps::parse_allow("all"), Policy::All);
    }

    #[test]
    fn parse_empty_is_empty_list() {
        assert_eq!(Caps::parse_allow(""), Policy::List(vec![]));
    }

    #[test]
    fn parse_single_item() {
        assert_eq!(
            Caps::parse_allow("example.com"),
            Policy::List(vec!["example.com".to_owned()])
        );
    }

    #[test]
    fn parse_comma_separated() {
        assert_eq!(
            Caps::parse_allow("a.com,b.com,c.com"),
            Policy::List(vec![
                "a.com".to_owned(),
                "b.com".to_owned(),
                "c.com".to_owned()
            ])
        );
    }

    #[test]
    fn parse_whitespace_trimmed() {
        assert_eq!(
            Caps::parse_allow(" a.com , b.com "),
            Policy::List(vec!["a.com".to_owned(), "b.com".to_owned()])
        );
    }

    // ── default is permissive ─────────────────────────────────────────────────

    #[test]
    fn default_caps_permit_everything() {
        let caps = Caps::default();
        assert!(caps.check_net("https://evil.example").is_ok());
        assert!(caps.check_read("/etc/passwd").is_ok());
        assert!(caps.check_write("/etc/passwd").is_ok());
        assert!(caps.check_run("rm").is_ok());
    }

    // ── check_net ─────────────────────────────────────────────────────────────

    #[test]
    fn net_all_policy_allows_any() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::List(vec![]),
            write: Policy::List(vec![]),
            run: Policy::List(vec![]),
            env: Policy::All,
        };
        assert!(caps.check_net("https://evil.example").is_ok());
    }

    #[test]
    fn net_empty_list_blocks_all() {
        let caps = Caps::Restricted {
            net: Policy::List(vec![]),
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        let err = caps.check_net("https://example.com").unwrap_err();
        assert!(err.contains("--allow-net"), "msg={err}");
        assert!(err.contains("example.com"), "msg={err}");
    }

    #[test]
    fn net_allowlisted_host_passes() {
        let caps = Caps::Restricted {
            net: Policy::List(vec!["example.com".to_owned()]),
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_net("https://example.com/api").is_ok());
    }

    #[test]
    fn net_non_allowlisted_host_blocked() {
        let caps = Caps::Restricted {
            net: Policy::List(vec!["example.com".to_owned()]),
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        let err = caps.check_net("https://evil.example").unwrap_err();
        assert!(err.contains("--allow-net"), "msg={err}");
    }

    #[test]
    fn net_wildcard_subdomain() {
        let caps = Caps::Restricted {
            net: Policy::List(vec!["*.example.com".to_owned()]),
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_net("https://api.example.com/data").is_ok());
        assert!(caps.check_net("https://example.com/data").is_ok());
        assert!(caps.check_net("https://other.org").is_err());
    }

    // ── check_read ────────────────────────────────────────────────────────────

    #[test]
    fn read_empty_list_blocks_all() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::List(vec![]),
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_read("/etc/passwd").is_err());
    }

    #[test]
    fn read_prefix_allows_subpath() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::List(vec!["/tmp".to_owned()]),
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_read("/tmp/foo.txt").is_ok());
        assert!(caps.check_read("/tmp").is_ok());
    }

    #[test]
    fn read_prefix_does_not_allow_sibling() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::List(vec!["/tmp".to_owned()]),
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_read("/tmpfoo").is_err());
        assert!(caps.check_read("/etc/passwd").is_err());
    }

    // ── check_write ───────────────────────────────────────────────────────────

    #[test]
    fn write_prefix_enforced() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::List(vec!["/tmp".to_owned()]),
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_write("/tmp/out.txt").is_ok());
        assert!(caps.check_write("/etc/passwd").is_err());
    }

    // ── check_run ─────────────────────────────────────────────────────────────

    #[test]
    fn run_empty_list_blocks_all() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::List(vec![]),
            env: Policy::All,
        };
        assert!(caps.check_run("ls").is_err());
    }

    #[test]
    fn run_allowlisted_cmd_passes() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::List(vec!["ls".to_owned()]),
            env: Policy::All,
        };
        assert!(caps.check_run("ls").is_ok());
        assert!(caps.check_run("/usr/bin/ls").is_ok()); // basename match
        assert!(caps.check_run("rm").is_err());
    }

    // ── extract_host ──────────────────────────────────────────────────────────

    #[test]
    fn extract_host_https() {
        assert_eq!(extract_host("https://example.com/path?q=1"), "example.com");
    }

    #[test]
    fn extract_host_http() {
        assert_eq!(extract_host("http://api.example.com"), "api.example.com");
    }

    #[test]
    fn extract_host_no_scheme() {
        assert_eq!(extract_host("example.com"), "example.com");
    }

    // ── path_matches ──────────────────────────────────────────────────────────

    #[test]
    fn path_matches_exact() {
        assert!(path_matches("/tmp", "/tmp"));
    }

    #[test]
    fn path_matches_sub() {
        assert!(path_matches("/tmp", "/tmp/foo/bar.txt"));
    }

    #[test]
    fn path_matches_no_sibling() {
        assert!(!path_matches("/tmp", "/tmpfoo"));
    }

    #[test]
    fn path_matches_empty_prefix_never() {
        assert!(!path_matches("", "/anything"));
    }

    #[test]
    fn path_matches_trailing_slash_prefix() {
        assert!(path_matches("/tmp/", "/tmp/foo"));
    }

    // ── check_env ─────────────────────────────────────────────────────────────

    #[test]
    fn env_permissive_allows_any() {
        let caps = Caps::default();
        assert!(caps.check_env("PATH").is_ok());
        assert!(caps.check_env("SECRET_TOKEN").is_ok());
    }

    #[test]
    fn env_all_policy_allows_any() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::All,
        };
        assert!(caps.check_env("PATH").is_ok());
    }

    #[test]
    fn env_empty_list_blocks_all() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::List(vec![]),
        };
        let err = caps.check_env("PATH").unwrap_err();
        assert!(err.contains("--allow-env"), "msg={err}");
        assert!(err.contains("PATH"), "msg={err}");
    }

    #[test]
    fn env_allowlisted_var_passes() {
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::List(vec!["PATH".to_owned(), "HOME".to_owned()]),
        };
        assert!(caps.check_env("PATH").is_ok());
        assert!(caps.check_env("HOME").is_ok());
        assert!(caps.check_env("SECRET_TOKEN").is_err());
    }

    #[test]
    fn env_bulk_snapshot_blocked_by_empty_list() {
        // env-all passes "*" as the name; an empty list blocks it.
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::List(vec![]),
        };
        assert!(caps.check_env("*").is_err());
    }

    #[test]
    fn env_bulk_snapshot_allowed_by_star_in_list() {
        // Explicit "*" in the allowlist permits env-all.
        let caps = Caps::Restricted {
            net: Policy::All,
            read: Policy::All,
            write: Policy::All,
            run: Policy::All,
            env: Policy::List(vec!["*".to_owned()]),
        };
        assert!(caps.check_env("*").is_ok());
    }
}
