//! Deterministic redaction for report envelopes and human-readable previews.
//!
//! Scrubs `$HOME` paths to `~`, strips OS username/hostname occurrences, and
//! removes `plsr_` / Bearer / Authorization tokens. Never reads clipboard,
//! project files, or audio media.

use crate::model::ReportEnvelope;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use std::{
    borrow::Cow,
    env,
    io::{Read, Write},
    path::Path,
};

const MAX_UNZIPPED_REDACT_BYTES: u64 = 40 * 1024 * 1024;

/// Environment-derived or explicitly injected redaction parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactionContext {
    pub home_dir: Option<String>,
    pub username: Option<String>,
    pub hostname: Option<String>,
}

impl RedactionContext {
    pub fn new(
        home_dir: Option<String>,
        username: Option<String>,
        hostname: Option<String>,
    ) -> Self {
        Self {
            home_dir: home_dir
                .map(|v| v.trim_end_matches('/').to_owned())
                .filter(|v| !v.is_empty()),
            username: username.filter(|v| v.len() >= 2),
            hostname: hostname.filter(|v| v.len() >= 2),
        }
    }

    pub fn from_env() -> Self {
        let home_dir = env::var("HOME")
            .ok()
            .map(|v| v.trim_end_matches('/').to_owned())
            .filter(|v| !v.is_empty());
        let username = env::var("USER")
            .ok()
            .or_else(|| env::var("USERNAME").ok())
            .or_else(|| {
                home_dir.as_deref().and_then(|home| {
                    Path::new(home)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                })
            })
            .filter(|v| v.len() >= 2);
        let hostname = env::var("HOSTNAME")
            .ok()
            .or_else(|| env::var("HOST").ok())
            .or_else(|| env::var("COMPUTERNAME").ok())
            .or_else(os_hostname)
            .filter(|v| v.len() >= 2);
        Self {
            home_dir,
            username,
            hostname,
        }
    }
}

fn os_hostname() -> Option<String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let uname = rustix::system::uname();
        let host = uname.nodename().to_string_lossy().trim().to_owned();
        (!host.is_empty()).then_some(host)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Deterministically scrub sensitive paths, identifiers, and tokens from `input`.
pub fn redact_text(input: &str, ctx: &RedactionContext) -> String {
    let mut text = Cow::Borrowed(input);

    // 1. Scrub exact $HOME paths (and common macOS/Linux user-home patterns) -> ~
    if let Some(home) = &ctx.home_dir {
        text = replace_path_prefix_case_insensitive(text, home.as_str(), "~");
        // Also handle escaped backslashes/JSON strings if any
        if home.contains('\\') {
            let escaped = home.replace('\\', "\\\\");
            text = replace_path_prefix_case_insensitive(text, &escaped, "~");
        }
    }
    if let Some(user) = &ctx.username {
        for prefix in ["/Users/", "/home/"] {
            let needle = format!("{prefix}{user}");
            text = replace_path_prefix_case_insensitive(text, &needle, "~");
        }
    }

    // 2. Scrub tokens (`plsr_...`, `Bearer ...`, `Authorization: ...`)
    text = scrub_plsr_tokens(text);
    text = scrub_bearer_tokens(text);
    text = scrub_authorization_headers(text);

    // 3. Scrub hostname occurrences (including `<host>.local`, case-insensitively)
    if let Some(host) = &ctx.hostname
        && host.len() >= 3
    {
        const LOCAL_SUFFIX: &[u8] = b".local";
        let local_variant = match host
            .len()
            .checked_sub(LOCAL_SUFFIX.len())
            .filter(|&split| {
                host.as_bytes()
                    .get(split..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(LOCAL_SUFFIX))
            })
            .and_then(|split| host.get(..split))
        {
            Some(stripped) => stripped.to_owned(),
            None => format!("{host}.local"),
        };
        if host.len() >= local_variant.len() {
            text = replace_bounded_identifier(text, host, "<host>");
            if local_variant.len() >= 3 {
                text = replace_bounded_identifier(text, &local_variant, "<host>");
            }
        } else {
            text = replace_bounded_identifier(text, &local_variant, "<host>");
            text = replace_bounded_identifier(text, host, "<host>");
        }
    }

    // 4. Scrub remaining standalone OS username occurrences
    if let Some(user) = &ctx.username
        && user.len() >= 3
    {
        text = replace_bounded_identifier(text, user, "<user>");
    }

    text.into_owned()
}

/// Produce a fully redacted copy of `envelope` (including gzipped session log).
pub fn redact_envelope(envelope: &ReportEnvelope, ctx: &RedactionContext) -> ReportEnvelope {
    let mut out = envelope.clone();
    out.user_summary = redact_text(&out.user_summary, ctx);
    out.runtime_context.status = redact_text(&out.runtime_context.status, ctx);
    out.runtime_context.last_error = out
        .runtime_context
        .last_error
        .as_deref()
        .map(|err| redact_text(err, ctx));
    out.runtime_context.audio.degraded_plugins = out
        .runtime_context
        .audio
        .degraded_plugins
        .iter()
        .map(|item| redact_text(item, ctx))
        .collect();
    out.runtime_context.loaded_plugins = out
        .runtime_context
        .loaded_plugins
        .iter()
        .map(|item| redact_text(item, ctx))
        .collect();
    out.digest_text = redact_text(&out.digest_text, ctx);
    out.log_gz_base64 = out
        .log_gz_base64
        .as_deref()
        .and_then(|encoded| redact_gzip_base64(encoded, ctx, MAX_UNZIPPED_REDACT_BYTES));
    if out.log_gz_base64.is_none() {
        out.log_line_count = 0;
        out.log_clipped_segments = false;
    }
    out
}

fn redact_gzip_base64(
    encoded: &str,
    ctx: &RedactionContext,
    max_expanded_bytes: u64,
) -> Option<String> {
    let gz_bytes = BASE64_STANDARD.decode(encoded).ok()?;
    // Hex writes one gzip member. Read through its footer before attaching it.
    let mut decoder = GzDecoder::new(gz_bytes.as_slice());
    let mut raw = Vec::new();
    let expanded = decoder
        .by_ref()
        .take(max_expanded_bytes.saturating_add(1))
        .read_to_end(&mut raw)
        .ok()?;
    if expanded as u64 > max_expanded_bytes || !decoder.get_ref().is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&raw);
    let redacted = redact_text(&text, ctx);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(redacted.as_bytes()).ok()?;
    let recompressed = encoder.finish().ok()?;
    if recompressed.len() > crate::model::MAX_LOG_GZ_BYTES {
        return None;
    }
    Some(BASE64_STANDARD.encode(recompressed))
}

/// Frozen display fields shared by successive edits to one report draft.
/// Stores only the printable runtime context and clipped digest, never the attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactedPreview {
    runtime: String,
    digest: String,
}

impl RedactedPreview {
    /// Build the display fields from an envelope that has already been redacted.
    pub fn from_redacted(envelope: &ReportEnvelope) -> Self {
        let ctx = &envelope.runtime_context;
        let audio = &ctx.audio;
        let attachment = match &envelope.log_gz_base64 {
            Some(b64) => {
                let approx_gz_bytes = (b64.len() * 3) / 4;
                format!(
                    "attached ({} lines, ~{} bytes gzipped{})",
                    envelope.log_line_count,
                    approx_gz_bytes,
                    if envelope.log_clipped_segments {
                        ", oldest segments clipped"
                    } else {
                        ""
                    }
                )
            }
            None => "omitted".to_owned(),
        };
        let last_error = ctx.last_error.as_deref().unwrap_or("none");
        let degraded = if audio.degraded_plugins.is_empty() {
            "none".to_owned()
        } else {
            audio.degraded_plugins.join(", ")
        };
        let loaded = if ctx.loaded_plugins.is_empty() {
            "none".to_owned()
        } else {
            ctx.loaded_plugins.join(", ")
        };
        let digest_preview = if envelope.digest_text.is_empty() {
            "(diagnostics not included)".to_owned()
        } else {
            let mut snippet: String = envelope.digest_text.chars().take(4096).collect();
            if snippet.len() < envelope.digest_text.len() {
                snippet.push_str("\n[preview truncated]");
            }
            snippet
        };

        let runtime = format!(
            "version: {} ({}, {})\n\
         platform: {}\n\
         reported_at_unix_nanos: {}\n\
         view: {} | status: {} | last_error: {}\n\
         audio: {} hz, mode={}, playing={}, buffering={}, cb_dropped={}, log_dropped={}\n\
         degraded_plugins: {}\n\
         loaded_plugins: {}\n\
         session_log: {}",
            ctx.build_label,
            ctx.source_sha,
            ctx.tree_state,
            ctx.platform,
            ctx.reported_at_unix_nanos,
            ctx.view_mode,
            ctx.status,
            last_error,
            audio.sample_rate,
            audio.mode,
            audio.playing,
            audio.buffering,
            audio.callback_dropped,
            audio.logger_dropped,
            degraded,
            loaded,
            attachment,
        );
        Self {
            runtime,
            digest: digest_preview,
        }
    }

    /// Format the frozen fields with the current kind and already-redacted summary.
    pub fn format(&self, kind: crate::ReportKind, redacted_summary: &str) -> String {
        let summary = if redacted_summary.trim().is_empty() {
            "(empty)"
        } else {
            redacted_summary
        };
        format!(
            "kind: {}\n{}\n\n--- summary ---\n{summary}\n\n--- diagnostic digest ---\n{}",
            kind.as_str(),
            self.runtime,
            self.digest
        )
    }
}

/// Format a human-readable preview of a redacted report envelope for in-app inspection.
pub fn format_redacted_preview(envelope: &ReportEnvelope) -> String {
    RedactedPreview::from_redacted(envelope).format(envelope.kind, &envelope.user_summary)
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn token_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|&&byte| is_token_char(byte))
        .count()
}

fn scrub_plsr_tokens<'a>(input: Cow<'a, str>) -> Cow<'a, str> {
    const PREFIX: &str = "plsr_";
    if !input.contains(PREFIX) {
        return input;
    }
    let mut out = String::with_capacity(input.len());
    let mut remaining = input.as_ref();
    while let Some((before, after)) = remaining.split_once(PREFIX) {
        out.push_str(before);
        out.push_str("[redacted-token]");
        remaining = &after[token_len(after.as_bytes())..];
    }
    out.push_str(remaining);
    Cow::Owned(out)
}

fn scrub_bearer_tokens<'a>(input: Cow<'a, str>) -> Cow<'a, str> {
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    for (start, _) in input.match_indices(['b', 'B']) {
        if start < copied
            || start + 7 > bytes.len()
            || !bytes[start..start + 6].eq_ignore_ascii_case(b"bearer")
            || !bytes[start + 6].is_ascii_whitespace()
            || (start > 0 && is_ident_char(bytes[start - 1]))
        {
            continue;
        }
        let mut token = start + 7;
        while matches!(bytes.get(token), Some(b' ' | b'\t')) {
            token += 1;
        }
        let len = token_len(&bytes[token..]);
        if len != 0 {
            if copied == 0 {
                out.reserve(input.len());
            }
            out.push_str(&input[copied..token]);
            out.push_str("[redacted-token]");
            copied = token + len;
        }
    }
    if copied == 0 {
        return input;
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

fn for_each_ascii_ci_candidate(input: &str, needle: &str, mut visit: impl FnMut(usize)) {
    let Some(first_char) = needle.chars().next() else {
        return;
    };
    if first_char.is_ascii_alphabetic() {
        let lower = first_char.to_ascii_lowercase();
        let upper = first_char.to_ascii_uppercase();
        for (start, _) in input.match_indices([lower, upper]) {
            visit(start);
        }
    } else {
        for (start, _) in input.match_indices(first_char) {
            visit(start);
        }
    }
}

fn replace_path_prefix_case_insensitive<'a>(
    input: Cow<'a, str>,
    needle: &str,
    replacement: &str,
) -> Cow<'a, str> {
    if needle.is_empty() || needle.len() > input.len() {
        return input;
    }
    let bytes = input.as_bytes();
    let needle_bytes = needle.as_bytes();
    let needle_len = needle.len();
    let mut out = String::new();
    let mut copied = 0;
    for_each_ascii_ci_candidate(&input, needle, |start| {
        if start < copied {
            return;
        }
        let end = start + needle_len;
        if end > bytes.len() || !input.is_char_boundary(end) {
            return;
        }
        if bytes[start..end].eq_ignore_ascii_case(needle_bytes)
            && (end == bytes.len() || !is_ident_char(bytes[end]))
        {
            if copied == 0 {
                out.reserve(input.len());
            }
            out.push_str(&input[copied..start]);
            out.push_str(replacement);
            copied = end;
        }
    });
    if copied == 0 {
        return input;
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

fn scrub_authorization_headers<'a>(input: Cow<'a, str>) -> Cow<'a, str> {
    const HEADER: &[u8] = b"Authorization:";
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    for (start, _) in input.match_indices(['a', 'A']) {
        if start < copied {
            continue;
        }
        let end = start + HEADER.len();
        if end <= bytes.len()
            && bytes[start..end].eq_ignore_ascii_case(HEADER)
            && (start == 0 || !is_ident_char(bytes[start - 1]))
        {
            if copied == 0 {
                out.reserve(input.len());
            }
            let line_end = input[start..]
                .find('\n')
                .map_or(input.len(), |offset| start + offset);
            out.push_str(&input[copied..start]);
            out.push_str("Authorization: [redacted]");
            copied = line_end;
        }
    }
    if copied == 0 {
        return input;
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

fn replace_bounded_identifier<'a>(
    input: Cow<'a, str>,
    needle: &str,
    replacement: &str,
) -> Cow<'a, str> {
    if needle.is_empty() || input.len() < needle.len() {
        return input;
    }
    let bytes = input.as_bytes();
    let needle_bytes = needle.as_bytes();
    let needle_len = needle.len();
    let mut out = String::new();
    let mut copied = 0;
    for_each_ascii_ci_candidate(&input, needle, |start| {
        if start < copied {
            return;
        }
        let end = start + needle_len;
        if end > bytes.len() || !input.is_char_boundary(end) {
            return;
        }
        if !bytes[start..end].eq_ignore_ascii_case(needle_bytes) {
            return;
        }
        let left_ok = start == 0 || !is_ident_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_char(bytes[end]);
        if left_ok && right_ok {
            if copied == 0 {
                out.reserve(input.len());
            }
            out.push_str(&input[copied..start]);
            out.push_str(replacement);
            copied = end;
        }
    });
    if copied == 0 {
        return input;
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AudioRuntimeSnapshot, ReportKind, RuntimeSnapshot};
    use hex_diagnostics::report::DiagnosticReportBundle;

    #[test]
    fn report_token_scrubbing_preserves_literal_runs_between_masks() {
        let input =
            "🎛plsr_音plsr_a-plsr_b, xBearer untouched; BEarER\t  one/2==! Bearer 🎹\nBearer plain";
        assert_eq!(
            redact_text(input, &RedactionContext::default()),
            "🎛[redacted-token]音[redacted-token], xBearer untouched; BEarER\t  [redacted-token]! Bearer 🎹\nBearer [redacted-token]"
        );
    }

    #[test]
    fn bearer_redaction_preserves_separator_bytes_and_scrubs_mixed_spacing() {
        let input = "🎹 Bearer \t  sample.value, keep\nBearer    🎛\nBearer  ";
        assert_eq!(
            redact_text(input, &RedactionContext::default()),
            "🎹 Bearer \t  [redacted-token], keep\nBearer    🎛\nBearer  "
        );
    }

    #[test]
    fn unicode_report_lines_survive_header_redaction() {
        let report = "  playing 🎹音色\n  aUtHoRiZaTiOn: example\n短い\n";
        assert_eq!(
            redact_text(report, &RedactionContext::default()),
            "  playing 🎹音色\n  Authorization: [redacted]\n短い\n"
        );
    }

    #[test]
    fn redacts_home_username_hostname_and_tokens_deterministically() {
        let ctx = RedactionContext::new(
            Some("/Users/alice".into()),
            Some("alice".into()),
            Some("studio-mac.local".into()),
        );
        let raw = concat!(
            "opened /Users/alice/Projects/track.hex on studio-mac.local by alice\n",
            "Authorization: Bearer super_secret_xyz123\n",
            "leaked token=plsr_0123456789abcdef and Bearer another_token_99\n",
            "unrelated word malice should stay intact\n",
        );
        let scrubbed = redact_text(raw, &ctx);
        assert!(scrubbed.contains("~/Projects/track.hex"));
        assert!(scrubbed.contains("on <host> by <user>"));
        assert!(!scrubbed.contains("/Users/alice"));
        assert!(!scrubbed.contains("studio-mac"));
        assert!(!scrubbed.contains("plsr_0123456789abcdef"));
        assert!(!scrubbed.contains("super_secret_xyz123"));
        assert!(!scrubbed.contains("another_token_99"));
        assert!(
            scrubbed.contains("malice"),
            "must not mangle embedded substrings"
        );
    }

    #[test]
    fn gzip_redaction_requires_a_complete_valid_stream_within_the_limit() {
        let plain = b"example log\n";
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(plain).unwrap();
        let mut gz = encoder.finish().unwrap();
        let ctx = RedactionContext::default();
        let encoded = BASE64_STANDARD.encode(&gz);
        let limit = plain.len() as u64;
        let result = redact_gzip_base64(&encoded, &ctx, limit).unwrap();
        let bytes = BASE64_STANDARD.decode(result).unwrap();
        let mut text = String::new();
        GzDecoder::new(bytes.as_slice())
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text.as_bytes(), plain);
        assert!(redact_gzip_base64(&encoded, &ctx, limit - 1).is_none());

        let mut trailing = gz.clone();
        trailing.extend_from_slice(b"broken trailer");
        assert!(redact_gzip_base64(&BASE64_STANDARD.encode(trailing), &ctx, limit).is_none());

        // The first four bytes of the eight-byte gzip footer hold its CRC32.
        let footer = gz.len() - 8;
        gz[footer] ^= 1;
        assert!(redact_gzip_base64(&BASE64_STANDARD.encode(gz), &ctx, limit).is_none());
    }

    #[test]
    fn redacts_gzipped_attachment_and_formats_preview() {
        let ctx = RedactionContext::new(
            Some("/Users/bob".into()),
            Some("bob".into()),
            Some("bob-studio".into()),
        );
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(b"event message=\"path=/Users/bob/secret.wav token=plsr_topsecret\"\n")
            .unwrap();
        let gz = enc.finish().unwrap();
        let bundle = DiagnosticReportBundle {
            digest_text: "digest /Users/bob plsr_topsecret\n".into(),
            log_gz_bytes: gz,
            total_lines: 1,
            omitted_digest_lines: 0,
            clipped_segments: false,
            warnings: vec![],
        };
        let env = ReportEnvelope::with_request_id(
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into(),
            2,
            ReportKind::Bug,
            "failed at /Users/bob/file".into(),
            RuntimeSnapshot {
                build_label: "0.1.0 · deadbeef".into(),
                source_sha: "deadbeef".into(),
                tree_state: "clean".into(),
                platform: "macos-aarch64".into(),
                view_mode: "arrangement".into(),
                status: "error in /Users/bob".into(),
                last_error: Some("token plsr_topsecret".into()),
                audio: AudioRuntimeSnapshot {
                    sample_rate: 48_000,
                    mode: "resident".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(&bundle),
        );

        let redacted = redact_envelope(&env, &ctx);
        assert!(!redacted.user_summary.contains("/Users/bob"));
        assert!(!redacted.digest_text.contains("plsr_topsecret"));
        assert!(
            !redacted
                .runtime_context
                .last_error
                .as_deref()
                .unwrap()
                .contains("plsr_topsecret")
        );

        let decoded_gz = BASE64_STANDARD
            .decode(redacted.log_gz_base64.as_ref().unwrap())
            .unwrap();
        let mut plain = String::new();
        GzDecoder::new(decoded_gz.as_slice())
            .read_to_string(&mut plain)
            .unwrap();
        assert!(plain.contains("~/secret.wav"));
        assert!(!plain.contains("/Users/bob"));
        assert!(!plain.contains("plsr_topsecret"));

        let preview = format_redacted_preview(&redacted);
        assert!(preview.contains("kind: bug"));
        assert!(preview.contains("48000 hz"));
        assert!(preview.contains("~/file"));
        assert!(!preview.contains("plsr_topsecret"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn os_hostname_fallback_resolves_non_empty_name() {
        let host = os_hostname();
        assert!(
            host.as_deref().is_some_and(|h| !h.is_empty()),
            "expected uname nodename fallback on unix"
        );
    }

    #[test]
    fn scrubs_mid_line_authorization_headers_and_case_insensitive_user_homes() {
        let ctx = RedactionContext::new(
            Some("/Users/Alice".into()),
            Some("Alice".into()),
            Some("studio-mac".into()),
        );
        let raw = concat!(
            "http error: Authorization: Basic dXNlcjpwYXNz\n",
            "headers={authorization: Token abc123}\n",
            "MyAuthorization: harmless\n",
            "opened /users/alice/song.hex and /USERS/ALICE/clip.wav and /Users/alice_other/keep.wav\n",
        );
        let scrubbed = redact_text(raw, &ctx);
        assert!(scrubbed.contains("http error: Authorization: [redacted]\n"));
        assert!(scrubbed.contains("headers={Authorization: [redacted]\n"));
        assert!(scrubbed.contains("MyAuthorization: harmless\n"));
        assert!(!scrubbed.contains("dXNlcjpwYXNz"));
        assert!(!scrubbed.contains("abc123"));
        assert!(scrubbed.contains("opened ~/song.hex and ~/clip.wav"));
        assert!(scrubbed.contains("/Users/alice_other/keep.wav"));
    }

    #[test]
    fn redact_envelope_zeros_log_metadata_when_attachment_is_dropped() {
        let mut env = ReportEnvelope::with_request_id(
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into(),
            2,
            ReportKind::Bug,
            "corrupt attachment".into(),
            RuntimeSnapshot::default(),
            None,
        );
        env.log_gz_base64 = Some("not-valid-base64-or-gzip!!!".into());
        env.log_line_count = 42;
        env.log_clipped_segments = true;

        let redacted = redact_envelope(&env, &RedactionContext::default());
        assert!(redacted.log_gz_base64.is_none());
        assert_eq!(redacted.log_line_count, 0);
        assert!(!redacted.log_clipped_segments);
    }

    #[test]
    fn scrubs_hostnames_and_usernames_case_insensitively_preserving_non_matching_boundaries() {
        let ctx = RedactionContext::new(
            Some("/Users/Alice".into()),
            Some("Alice".into()),
            Some("Studio-Mac.local".into()),
        );
        let raw = "host=STUDIO-MAC.LOCAL user=ALICE and alice@studio-mac.local keep=MyAlice/superStudio-Mac.local";
        let scrubbed = redact_text(raw, &ctx);
        assert_eq!(
            scrubbed,
            "host=<host> user=<user> and <user>@<host> keep=MyAlice/superStudio-Mac.local"
        );
    }

    #[test]
    fn redacts_uppercase_local_hostname_short_variant_and_overlapping_identifiers() {
        // M14: uppercase/mixed-case `.LOCAL` hostname also redacts the bare short hostname.
        let ctx = RedactionContext::new(None, None, Some("Studio-Mac.LOCAL".into()));
        assert_eq!(
            redact_text(
                "on Studio-Mac and studio-mac.local and STUDIO-MAC.LOCAL",
                &ctx
            ),
            "on <host> and <host> and <host>"
        );

        let ctx_mixed = RedactionContext::new(None, None, Some("Studio-Mac.Local".into()));
        assert_eq!(redact_text("node=studio-mac", &ctx_mixed), "node=<host>");

        // M15: boundary-rejected match advances by one UTF-8 char so overlapping match is redacted.
        let ctx_overlap = RedactionContext::new(None, None, Some("mac-mac".into()));
        assert_eq!(redact_text("xmac-mac-mac", &ctx_overlap), "xmac-<host>");
        // Multi-byte UTF-8 safe advance on overlapping non-ASCII identifier.
        let ctx_utf8 = RedactionContext::new(None, None, Some("音-音".into()));
        assert_eq!(redact_text("x音-音-音", &ctx_utf8), "x音-<host>");
    }

    #[test]
    fn zero_match_redaction_passes_stay_borrowed_without_allocating() {
        let clean = "audio callback ok: 48000 hz, 256 frames, no secrets here";
        assert!(matches!(
            replace_path_prefix_case_insensitive(Cow::Borrowed(clean), "/Users/alice", "~"),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            scrub_plsr_tokens(Cow::Borrowed(clean)),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            scrub_bearer_tokens(Cow::Borrowed(clean)),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            scrub_authorization_headers(Cow::Borrowed(clean)),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            replace_bounded_identifier(Cow::Borrowed(clean), "studio-mac.local", "<host>"),
            Cow::Borrowed(_)
        ));
    }
}
