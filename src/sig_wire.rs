//! Native `sig-dsl`-compatible dual-render wire codec for `ilo mcp` responses.
//!
//! Produces a compact binary `SDSL` frame (magic + version + 64-bit schema ID +
//! canonical payload) alongside a deterministic, lossless `wire_human` Markdown
//! projection separating `active_facts`, `superseded`, `observations`, `ccr`,
//! `fix_plan`, and `receipt_digest` with zero prose ambiguity.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;

pub const SDSL_MAGIC: &[u8; 4] = b"SDSL";
pub const SDSL_VERSION: u8 = 1;
pub const SCHEMA_ILO_EXEC_V1: &str = "ilo-exec/v1";

/// Output projection format requested by MCP callers (`format` parameter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DualRenderFormat {
    #[default]
    Json,
    WireHuman,
    Sdsl,
}

impl DualRenderFormat {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("wire_human") => Self::WireHuman,
            Some("sdsl") => Self::Sdsl,
            _ => Self::Json,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::WireHuman => "wire_human",
            Self::Sdsl => "sdsl",
        }
    }
}

/// Deterministic FNV-1a 64-bit schema ID (compatible with `sig-dsl-kit` framing).
pub fn schema_id_u64(schema: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in schema.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FactEntry {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixPlanEntry {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Canonical typed frame for `ilo_sandbox_run`, `ilo_block_run`, and `check`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecutionFrame {
    pub schema: String,
    pub ok: bool,
    pub exit_code: i32,
    pub active_facts: Vec<FactEntry>,
    pub superseded: Vec<String>,
    pub observations: Vec<Value>,
    pub fix_plan: Vec<FixPlanEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ccr: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_digest: Option<String>,
    pub stdout_preview: String,
}

/// Encode an `ExecutionFrame` to compact `SDSL` binary bytes:
/// `[4B "SDSL"][1B version=1][8B schema_id BE][4B payload_len BE][canonical JSON bytes]`.
pub fn encode_sdsl_bytes(frame: &ExecutionFrame) -> Result<Vec<u8>, String> {
    let payload = serde_json::to_vec(frame).map_err(|e| format!("encode frame failed: {e}"))?;
    let len_u32 = u32::try_from(payload.len()).map_err(|_| "frame exceeds u32 max".to_string())?;
    let sid = schema_id_u64(&frame.schema);
    let mut out = Vec::with_capacity(4 + 1 + 8 + 4 + payload.len());
    out.extend_from_slice(SDSL_MAGIC);
    out.push(SDSL_VERSION);
    out.extend_from_slice(&sid.to_be_bytes());
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decode an `SDSL` binary frame back into an `ExecutionFrame`, verifying
/// magic, version, schema ID, and exact payload length fail-closed.
pub fn decode_sdsl_bytes(bytes: &[u8]) -> Result<ExecutionFrame, String> {
    if bytes.len() < 17 {
        return Err("truncated SDSL frame (< 17 bytes)".to_string());
    }
    if &bytes[0..4] != SDSL_MAGIC {
        return Err("invalid SDSL magic header".to_string());
    }
    if bytes[4] != SDSL_VERSION {
        return Err(format!("unsupported SDSL version: {}", bytes[4]));
    }
    let sid = u64::from_be_bytes(bytes[5..13].try_into().unwrap());
    let len = u32::from_be_bytes(bytes[13..17].try_into().unwrap()) as usize;
    if bytes.len() != 17 + len {
        return Err(format!(
            "SDSL payload length mismatch: header={len}, actual={}",
            bytes.len() - 17
        ));
    }
    let frame: ExecutionFrame =
        serde_json::from_slice(&bytes[17..]).map_err(|e| format!("invalid SDSL payload: {e}"))?;
    let expected_sid = schema_id_u64(&frame.schema);
    if sid != expected_sid {
        return Err(format!(
            "SDSL schema ID mismatch: header={sid:#018x}, expected={expected_sid:#018x}"
        ));
    }
    Ok(frame)
}

/// Encode to base64 string for transport in JSON/MCP/peer-bus envelopes.
pub fn encode_sdsl_base64(frame: &ExecutionFrame) -> Result<String, String> {
    let raw = encode_sdsl_bytes(frame)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(raw))
}

/// Reconstruct a deterministic, lossless Markdown projection directly from a
/// decoded `ExecutionFrame`.
pub fn render_wire_human(frame: &ExecutionFrame) -> String {
    let mut out = String::new();
    let status = if frame.ok { "OK" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# {} [{}] (exit={})",
        frame.schema, status, frame.exit_code
    );

    if !frame.active_facts.is_empty() {
        let _ = writeln!(out, "\n## Active Facts");
        for f in &frame.active_facts {
            let _ = writeln!(out, "- `{}`: {}", f.key, f.value);
        }
    }

    if !frame.superseded.is_empty() {
        let _ = writeln!(out, "\n## Superseded");
        for s in &frame.superseded {
            let _ = writeln!(out, "- ~~{}~~", s);
        }
    }

    if !frame.observations.is_empty() {
        let _ = writeln!(out, "\n## Observations");
        for obs in &frame.observations {
            let label = obs
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("observe");
            let val = obs.get("value").unwrap_or(obs);
            let _ = writeln!(out, "- `{label}` = `{val}`");
        }
    }

    if let Some(ref ccr) = frame.ccr {
        let _ = writeln!(out, "\n## CCR Pointer");
        let path = ccr.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let sha = ccr.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
        let bytes = ccr.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0);
        let lines = ccr.get("lines").and_then(|v| v.as_u64()).unwrap_or(0);
        let _ = writeln!(out, "- Path: `{path}`");
        let _ = writeln!(out, "- SHA-256: `{sha}` ({bytes} bytes, {lines} lines)");
    }

    if !frame.fix_plan.is_empty() {
        let _ = writeln!(out, "\n## Fix Plan");
        for fp in &frame.fix_plan {
            match &fp.hint {
                Some(h) if !h.is_empty() => {
                    let _ = writeln!(out, "- `[{}]` {} — hint: {}", fp.code, fp.message, h);
                }
                _ => {
                    let _ = writeln!(out, "- `[{}]` {}", fp.code, fp.message);
                }
            }
        }
    }

    if !frame.stdout_preview.is_empty() {
        let _ = writeln!(out, "\n## Output\n```text\n{}\n```", frame.stdout_preview);
    }

    if let Some(ref digest) = frame.receipt_digest {
        let _ = writeln!(out, "\n## Receipt\n- HMAC-SHA256: `{digest}`");
    }

    out
}

/// Build an `ExecutionFrame` from a `check` MCP diagnostic array.
pub fn frame_from_check(ok: bool, strict: bool, diagnostics: &[Value]) -> ExecutionFrame {
    let mut active_facts = vec![
        FactEntry {
            key: "tool".to_string(),
            value: "check".to_string(),
        },
        FactEntry {
            key: "strict".to_string(),
            value: strict.to_string(),
        },
        FactEntry {
            key: "diagnostic_count".to_string(),
            value: diagnostics.len().to_string(),
        },
    ];
    if ok {
        active_facts.push(FactEntry {
            key: "status".to_string(),
            value: "clean".to_string(),
        });
    }
    let fix_plan: Vec<FixPlanEntry> = diagnostics
        .iter()
        .map(|d| FixPlanEntry {
            code: d
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("ILO-DIAG")
                .to_string(),
            message: d
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            hint: d
                .get("hint")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| {
                    d.get("fix_plan")
                        .and_then(|fp| fp.get("summary"))
                        .and_then(|v| v.as_str())
                        .map(String::from)
                }),
        })
        .collect();

    ExecutionFrame {
        schema: SCHEMA_ILO_EXEC_V1.to_string(),
        ok,
        exit_code: if ok { 0 } else { 1 },
        active_facts,
        superseded: Vec::new(),
        observations: Vec::new(),
        fix_plan,
        ccr: None,
        receipt_digest: None,
        stdout_preview: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdsl_frame_roundtrips_and_projects_wire_human() {
        let frame = ExecutionFrame {
            schema: SCHEMA_ILO_EXEC_V1.to_string(),
            ok: true,
            exit_code: 0,
            active_facts: vec![
                FactEntry {
                    key: "tests_passed".into(),
                    value: "3".into(),
                },
                FactEntry {
                    key: "engines".into(),
                    value: "interp,vm".into(),
                },
            ],
            superseded: vec!["raw_stdout_inline".into()],
            observations: vec![serde_json::json!({"label": "rows", "value": 42})],
            fix_plan: vec![],
            ccr: Some(serde_json::json!({
                "path": "/tmp/ccr/abc.out",
                "sha256": "deadbeef",
                "bytes": 9000,
                "lines": 200
            })),
            receipt_digest: Some("0123456789abcdef".into()),
            stdout_preview: "summary: 42".into(),
        };

        let bytes = encode_sdsl_bytes(&frame).expect("encode");
        assert_eq!(&bytes[0..4], b"SDSL");
        let decoded = decode_sdsl_bytes(&bytes).expect("decode");
        assert_eq!(decoded, frame);

        let md = render_wire_human(&decoded);
        assert!(md.contains("# ilo-exec/v1 [OK]"));
        assert!(md.contains("## Active Facts"));
        assert!(md.contains("## Superseded"));
        assert!(md.contains("## Observations"));
        assert!(md.contains("## CCR Pointer"));
        assert!(md.contains("## Receipt"));
    }

    #[test]
    fn sdsl_decode_rejects_corrupted_magic_or_length() {
        let frame = frame_from_check(true, true, &[]);
        let mut bytes = encode_sdsl_bytes(&frame).unwrap();
        bytes[0] = b'X';
        assert!(decode_sdsl_bytes(&bytes).is_err());

        let mut bytes2 = encode_sdsl_bytes(&frame).unwrap();
        bytes2.push(0);
        assert!(decode_sdsl_bytes(&bytes2).is_err());
    }
}
