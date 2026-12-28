mod mcp;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt, fs,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use wait_timeout::ChildExt;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

pub use mcp::D2McpServer;

const DEFAULT_MAX_SOURCE_BYTES: usize = 1024 * 1024;
const DEFAULT_MAX_RENDER_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 20;
const MAX_TIMEOUT_SECONDS: u64 = 120;
const MAX_DIAGNOSTIC_BYTES: usize = 32 * 1024;
const MAX_PIPE_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
const PIPE_DRAIN_AFTER_EXIT_GRACE: Duration = Duration::from_secs(2);
const PIPE_DRAIN_AFTER_KILL_GRACE: Duration = Duration::from_millis(250);
const MAX_INLINE_SVG_BYTES: usize = 256 * 1024;
const MAX_D2_THEME_ID: i64 = 303;
pub const DEFAULT_MAX_CONCURRENCY: usize = 3;
pub const MAX_CONCURRENCY_CAP: usize = 16;

pub fn max_render_concurrency_from_env() -> usize {
    env_usize("D2_MCP_MAX_CONCURRENCY", DEFAULT_MAX_CONCURRENCY).clamp(1, MAX_CONCURRENCY_CAP)
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2StatusReport {
    pub status: D2BackendStatus,
    pub d2_binary: String,
    pub d2_version: Option<String>,
    pub workdir: String,
    pub max_source_bytes: i64,
    pub max_render_bytes: i64,
    pub default_timeout_seconds: i64,
    pub max_timeout_seconds: i64,
    pub supported_output_formats: Vec<D2OutputFormat>,
    pub remote_assets_default: RemoteAssetPolicy,
    pub reads_arbitrary_files: bool,
    pub writes_outside_workdir: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2CliListReport {
    pub status: D2CliListStatus,
    pub command: String,
    pub elapsed_ms: i64,
    pub d2_version: Option<String>,
    pub items_text: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum D2CliListStatus {
    Listed,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum D2BackendStatus {
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAssetPolicy {
    BlockedUnlessExplicitlyAllowed,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum D2OutputFormat {
    Svg,
    Png,
}

impl D2OutputFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png => "png",
        }
    }

    fn cli_value(self) -> &'static str {
        self.extension()
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2ValidateArgs {
    pub source: String,
    #[serde(default)]
    pub allow_remote_assets: bool,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2ValidateReport {
    pub status: D2ValidationStatus,
    pub source_bytes: i64,
    pub source_sha256: String,
    pub elapsed_ms: i64,
    pub d2_version: Option<String>,
    pub diagnostics: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum D2ValidationStatus {
    Valid,
    Invalid,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2FormatArgs {
    pub source: String,
    #[serde(default)]
    pub allow_remote_assets: bool,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2FormatReport {
    pub status: D2FormatStatus,
    pub source_bytes: i64,
    pub formatted_bytes: i64,
    pub changed: bool,
    pub formatted_source: String,
    pub formatted_sha256: String,
    pub elapsed_ms: i64,
    pub d2_version: Option<String>,
    pub diagnostics: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum D2FormatStatus {
    Formatted,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2RenderArgs {
    pub source: String,
    pub format: D2OutputFormat,
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub inline_svg: bool,
    #[serde(default)]
    pub allow_remote_assets: bool,
    #[serde(default)]
    pub theme: Option<i64>,
    #[serde(default)]
    pub dark_theme: Option<i64>,
    #[serde(default)]
    pub layout: Option<String>,
    #[serde(default)]
    pub sketch: bool,
    #[serde(default)]
    pub pad: Option<i64>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct D2RenderReport {
    pub status: D2RenderStatus,
    pub format: D2OutputFormat,
    pub source_bytes: i64,
    pub source_sha256: String,
    pub output_path: String,
    pub output_bytes: i64,
    pub output_sha256: String,
    pub inline_svg: Option<String>,
    pub elapsed_ms: i64,
    pub d2_version: Option<String>,
    pub diagnostics: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum D2RenderStatus {
    Rendered,
}

pub fn d2_status() -> D2StatusReport {
    let config = D2Config::from_env();
    let version = d2_version(&config.d2_binary);

    D2StatusReport {
        status: if version.is_some() {
            D2BackendStatus::Ready
        } else {
            D2BackendStatus::Unavailable
        },
        d2_binary: config.d2_binary,
        d2_version: version,
        workdir: config.workdir.display().to_string(),
        max_source_bytes: usize_to_i64(config.max_source_bytes),
        max_render_bytes: usize_to_i64(config.max_render_bytes),
        default_timeout_seconds: u64_to_i64(DEFAULT_TIMEOUT_SECONDS),
        max_timeout_seconds: u64_to_i64(MAX_TIMEOUT_SECONDS),
        supported_output_formats: vec![D2OutputFormat::Svg, D2OutputFormat::Png],
        remote_assets_default: RemoteAssetPolicy::BlockedUnlessExplicitlyAllowed,
        reads_arbitrary_files: false,
        writes_outside_workdir: false,
    }
}

pub fn list_d2_layouts() -> Result<D2CliListReport, D2McpError> {
    list_d2_cli_items("layout")
}

pub fn list_d2_themes() -> Result<D2CliListReport, D2McpError> {
    list_d2_cli_items("themes")
}

pub fn validate_d2(args: D2ValidateArgs) -> Result<D2ValidateReport, D2McpError> {
    let config = D2Config::from_env();
    validate_source(&args.source, args.allow_remote_assets, &config)?;
    let timeout = timeout_from_args(args.timeout_seconds)?;
    let mut input = source_tempfile(&args.source)?;
    let start = std::time::Instant::now();
    let output = run_d2(
        CommandSpec::new(&config.d2_binary)
            .arg("validate")
            .arg(input.path())
            .timeout(timeout),
    )?;
    input.flush()?;

    let diagnostics = diagnostics_from(&output);
    let status = if output.exit_success {
        D2ValidationStatus::Valid
    } else {
        D2ValidationStatus::Invalid
    };

    Ok(D2ValidateReport {
        status,
        source_bytes: usize_to_i64(args.source.len()),
        source_sha256: sha256_hex(args.source.as_bytes()),
        elapsed_ms: u128_to_i64(start.elapsed().as_millis()),
        d2_version: d2_version(&config.d2_binary),
        diagnostics,
    })
}

pub fn format_d2(args: D2FormatArgs) -> Result<D2FormatReport, D2McpError> {
    let config = D2Config::from_env();
    validate_source(&args.source, args.allow_remote_assets, &config)?;
    let timeout = timeout_from_args(args.timeout_seconds)?;
    let input = source_tempfile(&args.source)?;
    let start = std::time::Instant::now();
    let output = run_d2(
        CommandSpec::new(&config.d2_binary)
            .arg("fmt")
            .arg(input.path())
            .timeout(timeout),
    )?;
    if !output.exit_success {
        return Err(D2McpError::D2Failed(diagnostics_from(&output)));
    }
    let formatted_source = fs::read_to_string(input.path())?;
    let changed = formatted_source != args.source;

    Ok(D2FormatReport {
        status: D2FormatStatus::Formatted,
        source_bytes: usize_to_i64(args.source.len()),
        formatted_bytes: usize_to_i64(formatted_source.len()),
        changed,
        formatted_sha256: sha256_hex(formatted_source.as_bytes()),
        formatted_source,
        elapsed_ms: u128_to_i64(start.elapsed().as_millis()),
        d2_version: d2_version(&config.d2_binary),
        diagnostics: diagnostics_from(&output),
    })
}

pub fn render_d2(args: D2RenderArgs) -> Result<D2RenderReport, D2McpError> {
    let config = D2Config::from_env();
    render_d2_with_config(args, &config)
}

pub fn render_d2_with_config(
    args: D2RenderArgs,
    config: &D2Config,
) -> Result<D2RenderReport, D2McpError> {
    validate_source(&args.source, args.allow_remote_assets, config)?;
    validate_render_args(&args)?;
    let timeout = timeout_from_args(args.timeout_seconds)?;
    let input = source_tempfile(&args.source)?;
    let source_sha256 = sha256_hex(args.source.as_bytes());
    let prepared = prepare_safe_output_target(
        &config.workdir,
        args.output_path.as_deref(),
        args.format,
        &source_sha256,
        args.overwrite,
    )?;

    let temp_output = prepared.create_temp_output(args.format.extension())?;

    let start = std::time::Instant::now();
    let mut spec = CommandSpec::new(&config.d2_binary)
        .arg(input.path())
        .arg(temp_output.host_path())
        .arg("--stdout-format")
        .arg(args.format.cli_value())
        .arg("--timeout")
        .arg(timeout.as_secs().to_string())
        .timeout(
            timeout
                .checked_add(Duration::from_secs(2))
                .unwrap_or(timeout),
        );
    if let Some(theme) = args.theme {
        spec = spec.arg("--theme").arg(theme.to_string());
    }
    if let Some(dark_theme) = args.dark_theme {
        spec = spec.arg("--dark-theme").arg(dark_theme.to_string());
    }
    if let Some(layout) = args.layout.as_deref() {
        spec = spec.arg("--layout").arg(layout);
    }
    if args.sketch {
        spec = spec.arg("--sketch");
    }
    if let Some(pad) = args.pad {
        spec = spec.arg("--pad").arg(pad.to_string());
    }

    let output = run_d2(spec)?;
    if !output.exit_success {
        return Err(D2McpError::D2Failed(diagnostics_from(&output)));
    }

    let rendered = temp_output.read_bounded(config.max_render_bytes)?;
    let display_rel = relative_display(&prepared.canonical_workdir, &prepared.target_path);
    temp_output.persist_atomic(&prepared.file_name, args.overwrite, &display_rel)?;

    let inline_svg = if args.inline_svg && args.format == D2OutputFormat::Svg {
        if rendered.len() <= MAX_INLINE_SVG_BYTES {
            Some(String::from_utf8(rendered.clone()).map_err(|err| {
                D2McpError::InvalidInput(format!("rendered SVG is not valid UTF-8: {err}"))
            })?)
        } else {
            None
        }
    } else {
        None
    };

    Ok(D2RenderReport {
        status: D2RenderStatus::Rendered,
        format: args.format,
        source_bytes: usize_to_i64(args.source.len()),
        source_sha256,
        output_path: display_rel,
        output_bytes: usize_to_i64(rendered.len()),
        output_sha256: sha256_hex(&rendered),
        inline_svg,
        elapsed_ms: u128_to_i64(start.elapsed().as_millis()),
        d2_version: d2_version(&config.d2_binary),
        diagnostics: diagnostics_from(&output),
    })
}

#[derive(Debug, Clone)]
pub struct D2Config {
    pub d2_binary: String,
    pub workdir: PathBuf,
    pub max_source_bytes: usize,
    pub max_render_bytes: usize,
}

impl D2Config {
    pub fn from_env() -> Self {
        let d2_binary = env::var("D2_MCP_D2_BIN").unwrap_or_else(|_| "d2".to_string());
        let workdir = env::var_os("D2_MCP_WORKDIR")
            .map(PathBuf::from)
            .or_else(|| env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            d2_binary,
            workdir,
            max_source_bytes: env_usize("D2_MCP_MAX_SOURCE_BYTES", DEFAULT_MAX_SOURCE_BYTES),
            max_render_bytes: env_usize("D2_MCP_MAX_RENDER_BYTES", DEFAULT_MAX_RENDER_BYTES),
        }
    }
}

fn env_usize(name: &str, default_value: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default_value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssetViolation {
    LocalOrUnsafeAsset,
    RemoteAsset,
}

fn validate_source(
    source: &str,
    allow_remote_assets: bool,
    config: &D2Config,
) -> Result<(), D2McpError> {
    let bytes = source.as_bytes();
    if bytes.is_empty() {
        return Err(D2McpError::InvalidInput("source is empty".to_string()));
    }
    if bytes.len() > config.max_source_bytes {
        return Err(D2McpError::InvalidInput(format!(
            "source is {} bytes, limit is {} bytes",
            bytes.len(),
            config.max_source_bytes
        )));
    }
    if let Some(violation) = inspect_source_assets(source, allow_remote_assets) {
        return match violation {
            AssetViolation::LocalOrUnsafeAsset => Err(D2McpError::InvalidInput(
                "source references a local file or disallowed asset scheme (e.g. local @/...@ import, local icon path, file://, ftp://, data:, or protocol-relative // URL); local file reads and unsafe asset schemes are always blocked".to_string(),
            )),
            AssetViolation::RemoteAsset => Err(D2McpError::InvalidInput(
                "source references a remote http:// or https:// asset (e.g. icon, import, or embedded image); pass allow_remote_assets=true only when remote asset fetches are expected".to_string(),
            )),
        };
    }
    Ok(())
}

fn inspect_source_assets(source: &str, allow_remote_assets: bool) -> Option<AssetViolation> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut stmt = String::new();

    while i < len {
        // Block comment: """ ... """
        if i + 2 < len && &bytes[i..i + 3] == b"\"\"\"" {
            i += 3;
            while i < len {
                if i + 2 < len && &bytes[i..i + 3] == b"\"\"\"" {
                    i += 3;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Line comment: # ... \n
        if bytes[i] == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block string: |...| or ||...|| etc.
        if bytes[i] == b'|' {
            let start_pipes = i;
            while i < len && bytes[i] == b'|' {
                i += 1;
            }
            let pipe_count = i - start_pipes;
            let content_start = i;
            let mut content_end = len;
            while i < len {
                if bytes[i] == b'|' {
                    let close_start = i;
                    while i < len && bytes[i] == b'|' {
                        i += 1;
                    }
                    if i - close_start == pipe_count {
                        content_end = close_start;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            let block_content = &source[content_start..content_end];
            if let Some((raw_key, _)) = split_first_unquoted_colon(stmt.trim())
                && key_last_segment_is_icon(raw_key.trim())
                && let Some(violation) = classify_icon_value(block_content, allow_remote_assets)
            {
                return Some(violation);
            }
            if let Some(violation) = inspect_block_string(block_content, allow_remote_assets) {
                return Some(violation);
            }
            stmt.clear();
            continue;
        }

        // Quoted string: "..." or '...'
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 1;
                    if let Some(ch) = source[i..].chars().next() {
                        i += ch.len_utf8();
                    }
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            stmt.push_str(&source[start..i]);
            continue;
        }

        // Variable interpolation: ${...} (do not split on its braces)
        if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'}' && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len && bytes[i] == b'}' {
                i += 1;
            }
            stmt.push_str(&source[start..i]);
            continue;
        }

        // Statement boundaries
        if bytes[i] == b'\n' || bytes[i] == b';' || bytes[i] == b'{' || bytes[i] == b'}' {
            if let Some(violation) = inspect_statement(&stmt, allow_remote_assets) {
                return Some(violation);
            }
            stmt.clear();
            i += 1;
            continue;
        }

        if let Some(ch) = source[i..].chars().next() {
            stmt.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    inspect_statement(&stmt, allow_remote_assets)
}

fn inspect_statement(raw_stmt: &str, allow_remote_assets: bool) -> Option<AssetViolation> {
    let stmt = raw_stmt.trim();
    if stmt.is_empty() {
        return None;
    }

    if let Some(violation) = classify_import(stmt, allow_remote_assets) {
        return Some(violation);
    }

    let (raw_key, raw_value) = split_first_unquoted_colon(stmt)?;
    let value = raw_value.trim();
    if let Some(violation) = classify_import(value, allow_remote_assets) {
        return Some(violation);
    }

    let key = raw_key.trim();
    if key_last_segment_is_icon(key) {
        return classify_icon_value(value, allow_remote_assets);
    }

    None
}

fn inspect_block_string(content: &str, allow_remote_assets: bool) -> Option<AssetViolation> {
    let lower = content.to_ascii_lowercase();

    let mut rest = lower.as_str();
    while let Some(pos) = rest.find("![") {
        let after = &rest[pos + 2..];
        if let Some(close_bracket) = after.find("](") {
            let raw_target = after[close_bracket + 2..].trim_start();
            let target_end = raw_target
                .find(|c: char| c == ')' || c.is_whitespace())
                .unwrap_or(raw_target.len());
            let target = raw_target[..target_end]
                .trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'');
            if !target.is_empty() {
                if is_disallowed_scheme_or_protocol_relative(target) {
                    return Some(AssetViolation::LocalOrUnsafeAsset);
                }
                if is_http_or_https(target) {
                    if !allow_remote_assets {
                        return Some(AssetViolation::RemoteAsset);
                    }
                } else {
                    return Some(AssetViolation::LocalOrUnsafeAsset);
                }
            }
        }
        rest = after;
    }

    for tag in ["<img", "<image", "<iframe", "<script", "<link"] {
        if lower.contains(tag) {
            if lower.contains("file:")
                || lower.contains("ftp:")
                || lower.contains("data:")
                || lower.contains("\"//")
                || lower.contains("'//")
                || lower.contains("=//")
            {
                return Some(AssetViolation::LocalOrUnsafeAsset);
            }
            if lower.contains("http://") || lower.contains("https://") {
                if !allow_remote_assets {
                    return Some(AssetViolation::RemoteAsset);
                }
            } else {
                return Some(AssetViolation::LocalOrUnsafeAsset);
            }
        }
    }

    None
}

fn classify_import(text: &str, allow_remote_assets: bool) -> Option<AssetViolation> {
    let trimmed = text.trim();
    let after_at = if let Some(rest) = trimmed.strip_prefix("...") {
        rest.trim_start().strip_prefix('@')?
    } else {
        trimmed.strip_prefix('@')?
    };

    let target = unquote_d2_value(after_at.trim());
    if target.is_empty() {
        return Some(AssetViolation::LocalOrUnsafeAsset);
    }

    let lower = target.to_ascii_lowercase();
    if is_http_or_https(&lower) {
        if allow_remote_assets {
            None
        } else {
            Some(AssetViolation::RemoteAsset)
        }
    } else {
        Some(AssetViolation::LocalOrUnsafeAsset)
    }
}

fn classify_icon_value(raw_value: &str, allow_remote_assets: bool) -> Option<AssetViolation> {
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let unquoted = unquote_d2_value(trimmed);
    if unquoted.is_empty() {
        return None;
    }

    let lower = unquoted.to_ascii_lowercase();
    if lower.contains("${") {
        return if allow_remote_assets {
            Some(AssetViolation::LocalOrUnsafeAsset)
        } else {
            Some(AssetViolation::RemoteAsset)
        };
    }

    if is_disallowed_scheme_or_protocol_relative(&lower) {
        return Some(AssetViolation::LocalOrUnsafeAsset);
    }

    if is_http_or_https(&lower) {
        return if allow_remote_assets {
            None
        } else {
            Some(AssetViolation::RemoteAsset)
        };
    }

    Some(AssetViolation::LocalOrUnsafeAsset)
}

fn unquote_d2_value(value: &str) -> &str {
    let trimmed = value.trim();
    if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    }
}

fn is_http_or_https(lower: &str) -> bool {
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_disallowed_scheme_or_protocol_relative(lower: &str) -> bool {
    lower.starts_with("file:")
        || lower.starts_with("ftp:")
        || lower.starts_with("data:")
        || lower.starts_with("//")
}

fn split_first_unquoted_colon(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                if let Some(ch) = s[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
        } else if b == b':' {
            return Some((&s[..i], &s[i + 1..]));
        } else {
            i += 1;
        }
    }
    None
}

fn key_last_segment_is_icon(key: &str) -> bool {
    let bytes = key.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut last_dot: Option<usize> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                if let Some(ch) = key[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
        } else if b == b'.' {
            last_dot = Some(i);
            i += 1;
        } else {
            i += 1;
        }
    }
    let segment = match last_dot {
        Some(pos) => &key[pos + 1..],
        None => key,
    }
    .trim();
    let unquoted = if (segment.starts_with('"') && segment.ends_with('"') && segment.len() >= 2)
        || (segment.starts_with('\'') && segment.ends_with('\'') && segment.len() >= 2)
    {
        &segment[1..segment.len() - 1]
    } else {
        segment
    };
    unquoted.trim().eq_ignore_ascii_case("icon")
}

fn validate_render_args(args: &D2RenderArgs) -> Result<(), D2McpError> {
    if let Some(theme) = args.theme
        && !(0..=MAX_D2_THEME_ID).contains(&theme)
    {
        return Err(D2McpError::InvalidInput(format!(
            "theme must be between 0 and {MAX_D2_THEME_ID}"
        )));
    }
    if let Some(dark_theme) = args.dark_theme
        && !(-1..=MAX_D2_THEME_ID).contains(&dark_theme)
    {
        return Err(D2McpError::InvalidInput(format!(
            "dark_theme must be between -1 and {MAX_D2_THEME_ID}"
        )));
    }
    if let Some(pad) = args.pad
        && !(0..=1000).contains(&pad)
    {
        return Err(D2McpError::InvalidInput(
            "pad must be between 0 and 1000".to_string(),
        ));
    }
    if let Some(layout) = args.layout.as_deref()
        && (layout.is_empty()
            || layout.len() > 32
            || !layout
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
    {
        return Err(D2McpError::InvalidInput(
            "layout must be 1-32 chars and contain only ASCII letters, digits, '-' or '_'"
                .to_string(),
        ));
    }
    Ok(())
}

fn timeout_from_args(value: Option<u64>) -> Result<Duration, D2McpError> {
    let seconds = value.unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    if seconds == 0 || seconds > MAX_TIMEOUT_SECONDS {
        return Err(D2McpError::InvalidInput(format!(
            "timeout_seconds must be between 1 and {MAX_TIMEOUT_SECONDS}"
        )));
    }
    Ok(Duration::from_secs(seconds))
}

fn source_tempfile(source: &str) -> Result<NamedTempFile, D2McpError> {
    let mut file = NamedTempFile::with_suffix(".d2")?;
    file.write_all(source.as_bytes())?;
    file.flush()?;
    Ok(file)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod safe_fs {
    use super::{D2McpError, relative_display};
    use std::{
        ffi::{CString, OsStr, OsString, c_char},
        fs,
        io::{Error, ErrorKind, Read},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::ffi::OsStrExt,
        },
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    const O_RDONLY: i32 = 0o0;
    const O_WRONLY: i32 = 0o1;
    const O_CREAT: i32 = 0o100;
    const O_EXCL: i32 = 0o200;
    const O_NONBLOCK: i32 = 0o4000;
    const O_DIRECTORY: i32 = 0o200000;
    const O_NOFOLLOW: i32 = 0o400000;
    const O_CLOEXEC: i32 = 0o2000000;
    const RENAME_NOREPLACE: u32 = 1;

    const ENOENT: i32 = 2;
    const EEXIST: i32 = 17;
    const ENOTDIR: i32 = 20;
    const EINVAL: i32 = 22;
    const ENOSYS: i32 = 38;
    const ELOOP: i32 = 40;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" {
        fn open(pathname: *const c_char, flags: i32, ...) -> i32;
        fn openat(dirfd: i32, pathname: *const c_char, flags: i32, ...) -> i32;
        fn mkdirat(dirfd: i32, pathname: *const c_char, mode: u32) -> i32;
        fn renameat(
            olddirfd: i32,
            oldpath: *const c_char,
            newdirfd: i32,
            newpath: *const c_char,
        ) -> i32;
        fn renameat2(
            olddirfd: i32,
            oldpath: *const c_char,
            newdirfd: i32,
            newpath: *const c_char,
            flags: u32,
        ) -> i32;
        fn linkat(
            olddirfd: i32,
            oldpath: *const c_char,
            newdirfd: i32,
            newpath: *const c_char,
            flags: i32,
        ) -> i32;
        fn unlinkat(dirfd: i32, pathname: *const c_char, flags: i32) -> i32;
    }

    fn os_to_cstring(name: &OsStr) -> Result<CString, D2McpError> {
        CString::new(name.as_bytes()).map_err(|_| {
            D2McpError::InvalidInput("output_path contains interior NUL byte".to_string())
        })
    }

    pub(super) fn open_root_dir(canonical_workdir: &Path) -> Result<OwnedFd, D2McpError> {
        let c_path = os_to_cstring(canonical_workdir.as_os_str())?;
        // SAFETY: `c_path` is a valid NUL-terminated path; returned fd is checked for >= 0.
        let fd = unsafe { open(c_path.as_ptr(), O_RDONLY | O_DIRECTORY | O_CLOEXEC) };
        if fd < 0 {
            return Err(D2McpError::InvalidInput(format!(
                "D2_MCP_WORKDIR is not accessible ({}): {}",
                canonical_workdir.display(),
                Error::last_os_error()
            )));
        }
        // SAFETY: `fd >= 0` is a freshly opened owned file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn open_dir_segment_nofollow(parent_fd: &OwnedFd, seg: &OsStr) -> Result<OwnedFd, Error> {
        let c_seg = CString::new(seg.as_bytes())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "NUL byte in path segment"))?;
        // SAFETY: `parent_fd` is valid and `c_seg` is a NUL-terminated single path component.
        let fd = unsafe {
            openat(
                parent_fd.as_raw_fd(),
                c_seg.as_ptr(),
                O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: `fd >= 0` is a freshly opened owned directory file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub(super) fn ensure_dir_segment_nofollow(
        parent_fd: &OwnedFd,
        seg: &OsStr,
    ) -> Result<OwnedFd, D2McpError> {
        match open_dir_segment_nofollow(parent_fd, seg) {
            Ok(fd) => Ok(fd),
            Err(err) => match err.raw_os_error() {
                Some(ELOOP) => Err(D2McpError::InvalidInput(
                    "output_path must not traverse a symlink inside D2_MCP_WORKDIR".to_string(),
                )),
                Some(ENOTDIR) => Err(D2McpError::InvalidInput(
                    "output_path parent component is not a directory".to_string(),
                )),
                Some(ENOENT) => {
                    let c_seg = os_to_cstring(seg)?;
                    // SAFETY: `parent_fd` is valid and `c_seg` is a NUL-terminated directory name.
                    let rc = unsafe { mkdirat(parent_fd.as_raw_fd(), c_seg.as_ptr(), 0o755) };
                    if rc != 0 {
                        let mk_err = Error::last_os_error();
                        if mk_err.raw_os_error() != Some(EEXIST) {
                            return Err(D2McpError::Io(mk_err));
                        }
                    }
                    open_dir_segment_nofollow(parent_fd, seg).map_err(|open_err| {
                        match open_err.raw_os_error() {
                            Some(ELOOP) => D2McpError::InvalidInput(
                                "output_path must not traverse a symlink inside D2_MCP_WORKDIR"
                                    .to_string(),
                            ),
                            Some(ENOTDIR) => D2McpError::InvalidInput(
                                "output_path parent is not a real directory".to_string(),
                            ),
                            _ => D2McpError::Io(open_err),
                        }
                    })
                }
                _ => Err(D2McpError::Io(err)),
            },
        }
    }

    pub(super) fn check_target_in_dir(
        parent_fd: &OwnedFd,
        file_name: &OsStr,
        overwrite: bool,
        display_rel: &str,
    ) -> Result<(), D2McpError> {
        let c_name = os_to_cstring(file_name)?;
        // SAFETY: `parent_fd` is pinned to the verified workdir subtree; `O_NOFOLLOW | O_NONBLOCK`
        // rejects live & dangling symlinks with `ELOOP` and never blocks on FIFOs.
        let fd = unsafe {
            openat(
                parent_fd.as_raw_fd(),
                c_name.as_ptr(),
                O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = Error::last_os_error();
            return match err.raw_os_error() {
                Some(ENOENT) => Ok(()),
                Some(ELOOP) => Err(D2McpError::InvalidInput(
                    "output_path target must not be a symlink".to_string(),
                )),
                _ => Err(D2McpError::Io(err)),
            };
        }
        // SAFETY: `fd >= 0` is a freshly opened owned descriptor.
        let file = fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(D2McpError::InvalidInput(
                "output_path points to an existing directory".to_string(),
            ));
        }
        if !meta.is_file() {
            return Err(D2McpError::InvalidInput(
                "output_path target is not a regular file".to_string(),
            ));
        }
        if !overwrite {
            return Err(D2McpError::InvalidInput(format!(
                "output path already exists: {display_rel}; pass overwrite=true or choose a different relative output_path"
            )));
        }
        Ok(())
    }

    pub(super) struct DirScopedTempOutput<'a> {
        parent_fd: &'a OwnedFd,
        name_cstr: CString,
        host_path: PathBuf,
        persisted: bool,
    }

    impl<'a> DirScopedTempOutput<'a> {
        pub(super) fn create(
            parent_fd: &'a OwnedFd,
            canonical_parent: &Path,
            ext: &str,
        ) -> Result<Self, D2McpError> {
            let pid = std::process::id();
            for _ in 0..64 {
                let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let name = format!(".d2-mcp-tmp-{pid}-{seq}-{:x}.{ext}", nanos & 0xffff_ffff);
                let name_cstr = CString::new(name.as_str()).map_err(|_| {
                    D2McpError::Backend("failed to build temporary filename".to_string())
                })?;
                // SAFETY: `parent_fd` is valid; `O_CREAT | O_EXCL | O_NOFOLLOW` creates a new
                // regular file strictly inside `parent_fd` without traversing symlinks.
                let fd = unsafe {
                    openat(
                        parent_fd.as_raw_fd(),
                        name_cstr.as_ptr(),
                        O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC,
                        0o600u32,
                    )
                };
                if fd >= 0 {
                    // Close initial empty fd so `d2` can write to the path; RAII `Drop` unlinks via `parent_fd`.
                    drop(unsafe { OwnedFd::from_raw_fd(fd) });
                    return Ok(Self {
                        parent_fd,
                        name_cstr,
                        host_path: canonical_parent.join(name),
                        persisted: false,
                    });
                }
                let err = Error::last_os_error();
                if err.raw_os_error() != Some(EEXIST) {
                    return Err(D2McpError::Io(err));
                }
            }
            Err(D2McpError::Backend(
                "failed to allocate unique temporary output file".to_string(),
            ))
        }

        pub(super) fn host_path(&self) -> &Path {
            &self.host_path
        }

        pub(super) fn read_bounded(&self, max_bytes: usize) -> Result<Vec<u8>, D2McpError> {
            // SAFETY: open strictly relative to pinned `parent_fd` with `O_NOFOLLOW | O_NONBLOCK`.
            let fd = unsafe {
                openat(
                    self.parent_fd.as_raw_fd(),
                    self.name_cstr.as_ptr(),
                    O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
                )
            };
            if fd < 0 {
                let err = Error::last_os_error();
                if err.raw_os_error() == Some(ELOOP) {
                    return Err(D2McpError::InvalidInput(
                        "rendered temporary output became a symlink".to_string(),
                    ));
                }
                return Err(D2McpError::Io(err));
            }
            // SAFETY: `fd >= 0` is a freshly opened owned descriptor.
            let file = fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
            let meta = file.metadata()?;
            if !meta.is_file() {
                return Err(D2McpError::InvalidInput(
                    "rendered temporary output is not a regular file".to_string(),
                ));
            }
            let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
            if meta.len() > max_bytes_u64 {
                return Err(D2McpError::InvalidInput(format!(
                    "rendered output is {} bytes, limit is {} bytes",
                    meta.len(),
                    max_bytes
                )));
            }
            let cap_hint = usize::try_from(meta.len()).unwrap_or(0).min(max_bytes);
            let mut rendered = Vec::with_capacity(cap_hint);
            file.take(max_bytes_u64.saturating_add(1))
                .read_to_end(&mut rendered)?;
            if rendered.len() > max_bytes {
                return Err(D2McpError::InvalidInput(format!(
                    "rendered output exceeds limit of {max_bytes} bytes"
                )));
            }
            Ok(rendered)
        }

        pub(super) fn persist_atomic(
            mut self,
            target_name: &OsStr,
            overwrite: bool,
            display_rel: &str,
        ) -> Result<(), D2McpError> {
            check_target_in_dir(self.parent_fd, target_name, overwrite, display_rel)?;
            let target_cstr = os_to_cstring(target_name)?;
            if overwrite {
                // SAFETY: Both paths are single-component names pinned inside `self.parent_fd`.
                // `renameat` atomically replaces the target directory entry without following symlinks.
                let rc = unsafe {
                    renameat(
                        self.parent_fd.as_raw_fd(),
                        self.name_cstr.as_ptr(),
                        self.parent_fd.as_raw_fd(),
                        target_cstr.as_ptr(),
                    )
                };
                if rc != 0 {
                    return Err(D2McpError::Io(Error::last_os_error()));
                }
                self.persisted = true;
                return Ok(());
            }

            // SAFETY: Atomic no-clobber rename strictly inside `self.parent_fd`.
            let rc = unsafe {
                renameat2(
                    self.parent_fd.as_raw_fd(),
                    self.name_cstr.as_ptr(),
                    self.parent_fd.as_raw_fd(),
                    target_cstr.as_ptr(),
                    RENAME_NOREPLACE,
                )
            };
            if rc == 0 {
                self.persisted = true;
                return Ok(());
            }
            let err = Error::last_os_error();
            match err.raw_os_error() {
                Some(EEXIST) => Err(D2McpError::InvalidInput(format!(
                    "output path already exists: {display_rel}; pass overwrite=true or choose a different relative output_path"
                ))),
                Some(ENOSYS) | Some(EINVAL) => {
                    // Fallback for filesystems without `RENAME_NOREPLACE`: atomic `linkat` + `unlinkat`.
                    let link_rc = unsafe {
                        linkat(
                            self.parent_fd.as_raw_fd(),
                            self.name_cstr.as_ptr(),
                            self.parent_fd.as_raw_fd(),
                            target_cstr.as_ptr(),
                            0,
                        )
                    };
                    if link_rc != 0 {
                        let link_err = Error::last_os_error();
                        if link_err.raw_os_error() == Some(EEXIST) {
                            return Err(D2McpError::InvalidInput(format!(
                                "output path already exists: {display_rel}; pass overwrite=true or choose a different relative output_path"
                            )));
                        }
                        return Err(D2McpError::Io(link_err));
                    }
                    unsafe {
                        let _ = unlinkat(self.parent_fd.as_raw_fd(), self.name_cstr.as_ptr(), 0);
                    }
                    self.persisted = true;
                    Ok(())
                }
                _ => Err(D2McpError::Io(err)),
            }
        }
    }

    impl Drop for DirScopedTempOutput<'_> {
        fn drop(&mut self) {
            if !self.persisted {
                // SAFETY: `parent_fd` is borrowed and live for `'a`; removes only our temp entry.
                unsafe {
                    let _ = unlinkat(self.parent_fd.as_raw_fd(), self.name_cstr.as_ptr(), 0);
                }
            }
        }
    }

    pub(super) fn prepare_target(
        canonical_workdir: PathBuf,
        parent_segs: &[OsString],
        file_seg: &OsStr,
        overwrite: bool,
    ) -> Result<super::PreparedOutputTarget, D2McpError> {
        let mut current_fd = open_root_dir(&canonical_workdir)?;
        let mut current_dir = canonical_workdir.clone();
        for seg in parent_segs {
            current_fd = ensure_dir_segment_nofollow(&current_fd, seg)?;
            current_dir.push(seg);
        }
        let target_path = current_dir.join(file_seg);
        let display_rel = relative_display(&canonical_workdir, &target_path);
        check_target_in_dir(&current_fd, file_seg, overwrite, &display_rel)?;
        Ok(super::PreparedOutputTarget {
            canonical_workdir,
            canonical_parent: current_dir,
            target_path,
            file_name: file_seg.to_os_string(),
            parent_dir_fd: current_fd,
        })
    }
}

#[derive(Debug)]
struct PreparedOutputTarget {
    canonical_workdir: PathBuf,
    canonical_parent: PathBuf,
    target_path: PathBuf,
    file_name: OsString,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    parent_dir_fd: std::os::fd::OwnedFd,
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
struct FallbackTempOutput {
    temp_path: tempfile::TempPath,
    canonical_workdir: PathBuf,
    canonical_parent: PathBuf,
    target_path: PathBuf,
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
impl FallbackTempOutput {
    fn host_path(&self) -> &Path {
        self.temp_path.as_ref()
    }

    fn read_bounded(&self, max_bytes: usize) -> Result<Vec<u8>, D2McpError> {
        let meta = fs::symlink_metadata(&self.temp_path)?;
        if meta.file_type().is_symlink() {
            return Err(D2McpError::InvalidInput(
                "rendered temporary output became a symlink".to_string(),
            ));
        }
        if !meta.is_file() {
            return Err(D2McpError::InvalidInput(
                "rendered temporary output is not a regular file".to_string(),
            ));
        }
        let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if meta.len() > max_bytes_u64 {
            return Err(D2McpError::InvalidInput(format!(
                "rendered output is {} bytes, limit is {} bytes",
                meta.len(),
                max_bytes
            )));
        }
        let file = fs::File::open(&self.temp_path)?;
        let mut rendered = Vec::new();
        file.take(max_bytes_u64.saturating_add(1))
            .read_to_end(&mut rendered)?;
        if rendered.len() > max_bytes {
            return Err(D2McpError::InvalidInput(format!(
                "rendered output exceeds limit of {max_bytes} bytes"
            )));
        }
        Ok(rendered)
    }

    fn persist_atomic(
        self,
        _target_name: &OsStr,
        overwrite: bool,
        display_rel: &str,
    ) -> Result<(), D2McpError> {
        let rechecked_parent = fs::canonicalize(&self.canonical_parent)?;
        if !rechecked_parent.starts_with(&self.canonical_workdir) {
            return Err(D2McpError::InvalidInput(
                "output_path parent escaped D2_MCP_WORKDIR".to_string(),
            ));
        }
        match fs::symlink_metadata(&self.target_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(D2McpError::InvalidInput(
                        "output_path target must not be a symlink".to_string(),
                    ));
                }
                if meta.is_dir() {
                    return Err(D2McpError::InvalidInput(
                        "output_path points to an existing directory".to_string(),
                    ));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(D2McpError::Io(err)),
        }
        if overwrite {
            self.temp_path
                .persist(&self.target_path)
                .map_err(|err| D2McpError::Io(err.error))?;
        } else {
            self.temp_path
                .persist_noclobber(&self.target_path)
                .map_err(|err| {
                    if err.error.kind() == ErrorKind::AlreadyExists {
                        D2McpError::InvalidInput(format!(
                            "output path already exists: {display_rel}; pass overwrite=true or choose a different relative output_path"
                        ))
                    } else {
                        D2McpError::Io(err.error)
                    }
                })?;
        }
        Ok(())
    }
}

impl PreparedOutputTarget {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn create_temp_output(
        &self,
        ext: &str,
    ) -> Result<safe_fs::DirScopedTempOutput<'_>, D2McpError> {
        safe_fs::DirScopedTempOutput::create(&self.parent_dir_fd, &self.canonical_parent, ext)
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    fn create_temp_output(&self, ext: &str) -> Result<FallbackTempOutput, D2McpError> {
        let suffix = format!(".{ext}");
        let temp_path = tempfile::Builder::new()
            .prefix(".d2-mcp-tmp-")
            .suffix(&suffix)
            .tempfile_in(&self.canonical_parent)?
            .into_temp_path();
        Ok(FallbackTempOutput {
            temp_path,
            canonical_workdir: self.canonical_workdir.clone(),
            canonical_parent: self.canonical_parent.clone(),
            target_path: self.target_path.clone(),
        })
    }
}

fn collect_normal_relative_segments(path: &Path) -> Result<Vec<OsString>, D2McpError> {
    if path.as_os_str().is_empty() {
        return Err(D2McpError::InvalidInput("output_path is empty".to_string()));
    }
    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(seg) => segments.push(seg.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(D2McpError::InvalidInput(
                    "output_path must be relative and stay inside D2_MCP_WORKDIR".to_string(),
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(D2McpError::InvalidInput(
            "output_path must reference a file inside D2_MCP_WORKDIR".to_string(),
        ));
    }
    Ok(segments)
}

fn prepare_safe_output_target(
    workdir: &Path,
    output_path: Option<&str>,
    format: D2OutputFormat,
    source_sha256: &str,
    overwrite: bool,
) -> Result<PreparedOutputTarget, D2McpError> {
    let relative_path = output_path.map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(".d2-mcp-output").join(format!(
            "{}.{}",
            &source_sha256[..16],
            format.extension()
        ))
    });
    let segments = collect_normal_relative_segments(&relative_path)?;
    let canonical_workdir = fs::canonicalize(workdir).map_err(|err| {
        D2McpError::InvalidInput(format!(
            "D2_MCP_WORKDIR is not accessible ({}): {err}",
            workdir.display()
        ))
    })?;
    if !canonical_workdir.is_dir() {
        return Err(D2McpError::InvalidInput(
            "D2_MCP_WORKDIR is not a directory".to_string(),
        ));
    }

    let (file_seg, parent_segs) = segments
        .split_last()
        .ok_or_else(|| D2McpError::InvalidInput("output_path is empty".to_string()))?;

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        safe_fs::prepare_target(canonical_workdir, parent_segs, file_seg, overwrite)
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let mut current_dir = canonical_workdir.clone();
        for seg in parent_segs {
            current_dir.push(seg);
            match fs::symlink_metadata(&current_dir) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(D2McpError::InvalidInput(
                            "output_path must not traverse a symlink inside D2_MCP_WORKDIR"
                                .to_string(),
                        ));
                    }
                    if !meta.is_dir() {
                        return Err(D2McpError::InvalidInput(
                            "output_path parent component is not a directory".to_string(),
                        ));
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    if let Err(create_err) = fs::create_dir(&current_dir)
                        && create_err.kind() != ErrorKind::AlreadyExists
                    {
                        return Err(D2McpError::Io(create_err));
                    }
                    let meta = fs::symlink_metadata(&current_dir)?;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(D2McpError::InvalidInput(
                            "output_path parent is not a real directory".to_string(),
                        ));
                    }
                }
                Err(err) => return Err(D2McpError::Io(err)),
            }
            let canonical_dir = fs::canonicalize(&current_dir)?;
            if !canonical_dir.starts_with(&canonical_workdir) {
                return Err(D2McpError::InvalidInput(
                    "output_path parent escaped D2_MCP_WORKDIR".to_string(),
                ));
            }
        }

        let canonical_parent = fs::canonicalize(&current_dir)?;
        if !canonical_parent.starts_with(&canonical_workdir) {
            return Err(D2McpError::InvalidInput(
                "output_path parent escaped D2_MCP_WORKDIR".to_string(),
            ));
        }

        let target_path = canonical_parent.join(file_seg);
        match fs::symlink_metadata(&target_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(D2McpError::InvalidInput(
                        "output_path target must not be a symlink".to_string(),
                    ));
                }
                if meta.is_dir() {
                    return Err(D2McpError::InvalidInput(
                        "output_path points to an existing directory".to_string(),
                    ));
                }
                if !overwrite {
                    return Err(D2McpError::InvalidInput(format!(
                        "output path already exists: {}; pass overwrite=true or choose a different relative output_path",
                        relative_display(&canonical_workdir, &target_path)
                    )));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(D2McpError::Io(err)),
        }

        Ok(PreparedOutputTarget {
            canonical_workdir,
            canonical_parent,
            target_path,
            file_name: file_seg.to_os_string(),
        })
    }
}

fn relative_display(workdir: &Path, output_path: &Path) -> String {
    output_path
        .strip_prefix(workdir)
        .unwrap_or(output_path)
        .display()
        .to_string()
}

#[derive(Debug)]
struct CommandSpec {
    program: String,
    args: Vec<OsString>,
    timeout: Duration,
}

impl CommandSpec {
    fn new(program: &str) -> Self {
        Self {
            program: program.to_string(),
            args: Vec::new(),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECONDS),
        }
    }

    fn arg<T: AsRef<OsStr>>(mut self, arg: T) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Debug)]
struct CommandOutput {
    exit_success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn read_pipe_bounded<R: Read>(mut reader: R, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let mut captured = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if captured.len() < max_bytes {
                    let remaining = max_bytes - captured.len();
                    let take = n.min(remaining);
                    captured.extend_from_slice(&chunk[..take]);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(captured)
}

fn kill_child_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if let Ok(pgid) = i32::try_from(pid)
            && pgid > 1
        {
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            const SIGKILL: i32 = 9;
            const ESRCH: i32 = 3;
            // SAFETY: `pgid > 1`, so `-pgid` strictly targets the child's dedicated
            // process group created via `CommandExt::process_group(0)`, and `child` has not
            // been reaped yet so its PID/PGID cannot have been recycled.
            let rc = unsafe { kill(-pgid, SIGKILL) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(ESRCH) {
                    eprintln!("d2-mcp: kill(-{pgid}, SIGKILL) failed: {err}");
                }
            }
        }
    }
    let _ = child.kill();
}

fn collect_pipe_until(
    rx: &mpsc::Receiver<std::io::Result<Vec<u8>>>,
    deadline: Instant,
    stream_name: &str,
) -> Result<Option<Vec<u8>>, D2McpError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(remaining) {
        Ok(Ok(bytes)) => Ok(Some(bytes)),
        Ok(Err(err)) => Err(D2McpError::Io(err)),
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(D2McpError::Backend(format!(
            "{stream_name} reader thread panicked"
        ))),
    }
}

fn run_d2(spec: CommandSpec) -> Result<CommandOutput, D2McpError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| D2McpError::Backend(format!("failed to start {}: {err}", spec.program)))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let (stdout_tx, stdout_rx) = mpsc::sync_channel(1);
    let (stderr_tx, stderr_rx) = mpsc::sync_channel(1);

    thread::spawn(move || {
        let res = match stdout_pipe {
            Some(pipe) => read_pipe_bounded(pipe, MAX_PIPE_CAPTURE_BYTES),
            None => Ok(Vec::new()),
        };
        let _ = stdout_tx.send(res);
    });
    thread::spawn(move || {
        let res = match stderr_pipe {
            Some(pipe) => read_pipe_bounded(pipe, MAX_PIPE_CAPTURE_BYTES),
            None => Ok(Vec::new()),
        };
        let _ = stderr_tx.send(res);
    });

    match child.wait_timeout(spec.timeout) {
        Ok(Some(status)) => {
            let drain_grace =
                PIPE_DRAIN_AFTER_EXIT_GRACE.min(spec.timeout.max(PIPE_DRAIN_AFTER_KILL_GRACE));
            let deadline = Instant::now() + drain_grace;
            let Some(stdout) = collect_pipe_until(&stdout_rx, deadline, "stdout")? else {
                return Err(D2McpError::Timeout(
                    "d2 exited but a descendant kept stdout open past drain timeout".to_string(),
                ));
            };
            let Some(stderr) = collect_pipe_until(&stderr_rx, deadline, "stderr")? else {
                return Err(D2McpError::Timeout(
                    "d2 exited but a descendant kept stderr open past drain timeout".to_string(),
                ));
            };
            Ok(CommandOutput {
                exit_success: status.success(),
                stdout,
                stderr,
            })
        }
        Ok(None) => {
            kill_child_process_group(&mut child);
            let _ = child.wait();
            let kill_deadline = Instant::now() + PIPE_DRAIN_AFTER_KILL_GRACE;
            let _ = collect_pipe_until(&stdout_rx, kill_deadline, "stdout");
            let _ = collect_pipe_until(&stderr_rx, kill_deadline, "stderr");
            Err(D2McpError::Timeout(format!(
                "d2 exceeded {}s timeout",
                spec.timeout.as_secs()
            )))
        }
        Err(err) => {
            kill_child_process_group(&mut child);
            let _ = child.wait();
            let kill_deadline = Instant::now() + PIPE_DRAIN_AFTER_KILL_GRACE;
            let _ = collect_pipe_until(&stdout_rx, kill_deadline, "stdout");
            let _ = collect_pipe_until(&stderr_rx, kill_deadline, "stderr");
            Err(D2McpError::Io(err))
        }
    }
}

fn d2_version(binary: &str) -> Option<String> {
    let output = run_d2(
        CommandSpec::new(binary)
            .arg("--version")
            .timeout(Duration::from_secs(5)),
    )
    .ok()?;
    if !output.exit_success {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.trim();
    if version.is_empty() {
        None
    } else {
        Some(version.to_string())
    }
}

fn list_d2_cli_items(subcommand: &str) -> Result<D2CliListReport, D2McpError> {
    let config = D2Config::from_env();
    let start = std::time::Instant::now();
    let output = run_d2(
        CommandSpec::new(&config.d2_binary)
            .arg(subcommand)
            .timeout(Duration::from_secs(10)),
    )?;
    if !output.exit_success {
        return Err(D2McpError::D2Failed(diagnostics_from(&output)));
    }
    Ok(D2CliListReport {
        status: D2CliListStatus::Listed,
        command: format!("d2 {subcommand}"),
        elapsed_ms: u128_to_i64(start.elapsed().as_millis()),
        d2_version: d2_version(&config.d2_binary),
        items_text: diagnostics_from(&output),
    })
}

fn diagnostics_from(output: &CommandOutput) -> String {
    let mut diagnostic = String::new();
    if !output.stdout.is_empty() {
        diagnostic.push_str(&String::from_utf8_lossy(&output.stdout));
    }
    if !output.stderr.is_empty() {
        if !diagnostic.is_empty() {
            diagnostic.push('\n');
        }
        diagnostic.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    truncate_diagnostic(&diagnostic)
}

fn truncate_diagnostic(text: &str) -> String {
    if text.len() <= MAX_DIAGNOSTIC_BYTES {
        return text.trim().to_string();
    }
    let mut end = MAX_DIAGNOSTIC_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = text[..end].to_string();
    truncated.push_str("\n[truncated]");
    truncated
}

fn sha256_hex(payload: &[u8]) -> String {
    let digest = Sha256::digest(payload);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn usize_to_i64(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn u128_to_i64(value: u128) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[derive(Debug)]
pub enum D2McpError {
    InvalidInput(String),
    Backend(String),
    D2Failed(String),
    Timeout(String),
    Io(std::io::Error),
}

impl fmt::Display for D2McpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(formatter, "invalid input: {message}"),
            Self::Backend(message) => write!(formatter, "backend error: {message}"),
            Self::D2Failed(message) => write!(formatter, "d2 failed: {message}"),
            Self::Timeout(message) => write!(formatter, "timeout: {message}"),
            Self::Io(error) => write!(formatter, "io error: {error}"),
        }
    }
}

impl std::error::Error for D2McpError {}

impl From<std::io::Error> for D2McpError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_source() {
        let config = D2Config::from_env();
        let err = validate_source("", false, &config).expect_err("empty source rejected");
        assert!(err.to_string().contains("source is empty"));
    }

    #[test]
    fn rejects_remote_assets_by_default() {
        let config = D2Config::from_env();
        for source in [
            "x: {icon: https://example.com/a.svg}",
            "x.icon: http://example.com/a.png",
            r#"x: { "icon": "https://example.com/a.svg" }"#,
            "classes: { svc: { icon: https://example.com/svc.svg } }",
            "vars: { u: https://example.com/a.svg }\nx.icon: ${u}",
            "doc: |md\n  ![logo](https://example.com/logo.png)\n|",
            "doc: |md\n  <img src=\"https://example.com/p.png\">\n|",
            "...@https://example.com/shared.d2",
        ] {
            let err = validate_source(source, false, &config)
                .expect_err(&format!("remote asset should be rejected: {source}"));
            assert!(
                err.to_string().contains("allow_remote_assets"),
                "unexpected error for {source}: {err}"
            );
        }
    }

    #[test]
    fn allows_urls_in_labels_links_comments_and_markdown_links() {
        let config = D2Config::from_env();
        for source in [
            "api: https://api.example.com/v1/webhooks",
            r#"api: "POST https://api.example.com/v1/webhooks""#,
            "client -> api: https://hooks.example.com/callback",
            "docs: { link: https://docs.example.com/api }",
            "docs.link: http://internal.example.local/spec",
            "# Reference: https://example.com/architecture\na -> b",
            "\"\"\"\nicon: https://example.com/ignored.svg\n@/etc/hostname\n\"\"\"\na -> b",
            "x: { label: ok # https://example.com/source }",
            "# Local import in comment: @/etc/hostname and ...@/etc/passwd\na -> b",
            "user: user@example.com",
            "client -> support: \"mailto:help@example.com\"",
            r#"handle: "@stranmor""#,
            r#""@handle": "quoted key with at-sign""#,
            "service_icon: https://example.com/info",
            "notes: |md\n  See [API docs](https://docs.example.com) or email user@example.com\n|",
            r#"x: "literal { icon: https://example.com/not-a-directive.svg }""#,
        ] {
            validate_source(source, false, &config)
                .unwrap_or_else(|err| panic!("safe URL reference rejected for `{source}`: {err}"));
        }
    }

    #[test]
    fn rejects_local_imports_local_icons_and_disallowed_schemes_always() {
        let config = D2Config::from_env();
        for source in [
            "a: @/etc/hostname",
            r#"a: @"/etc/hostname""#,
            "a: @'/etc/hostname'",
            "a: @./secret.d2",
            "a: @../secret.d2",
            "a: @shared",
            "...@/etc/hostname",
            "...@/home/stranmor/secret",
            "...@../../etc/passwd",
            "... @/etc/hostname",
            "a: @file:///etc/passwd",
            "...@file:///etc/passwd",
            "a: @ftp://evil.example/a.d2",
            "a: @data:text/plain,a->b",
            "a: @//evil.example/a.d2",
            "...@//evil.example/a.d2",
            "x: { icon: file:///etc/hostname }",
            "x: { icon: FILE:///etc/hostname }",
            "x: { icon: /etc/hostname }",
            "x: { icon: ./local.svg }",
            "x: { icon: ../secret.png }",
            "x: { icon: icons/db.svg }",
            r#"x.icon: "file:///etc/passwd""#,
            "x: { icon: ftp://evil.example/a.svg }",
            "x: { icon: data:image/svg+xml,<svg/> }",
            "x: { icon: //evil.example/a.svg }",
            "x.icon: |/etc/hostname|",
            "x.icon: |file:///etc/hostname|",
            "doc: |md\n  ![leak](file:///etc/hostname)\n|",
            "doc: |md\n  ![leak](//evil.example/a.png)\n|",
            "doc: |md\n  ![leak](/etc/hostname)\n|",
            "doc: |md\n  <img src=\"file:///etc/hostname\">\n|",
            "doc: |md\n  <img src=\"//evil.example/a.png\">\n|",
            "vars: { u: /etc/hostname }\nx.icon: ${u}",
        ] {
            for allow_remote in [false, true] {
                let err = validate_source(source, allow_remote, &config).expect_err(&format!(
                    "unsafe asset should be rejected (allow_remote={allow_remote}): {source}"
                ));
                assert!(
                    matches!(err, D2McpError::InvalidInput(_)),
                    "expected InvalidInput for `{source}` (allow_remote={allow_remote}), got: {err}"
                );
            }
        }
    }

    #[test]
    fn validate_d2_rejects_local_imports_and_file_icons_before_spawning_d2() {
        for source in [
            "a: @/etc/hostname",
            "...@/etc/hostname",
            "x: { icon: file:///etc/hostname }",
            "x: { icon: /etc/hostname }",
        ] {
            let err = validate_d2(D2ValidateArgs {
                source: source.to_string(),
                allow_remote_assets: true,
                timeout_seconds: Some(5),
            })
            .expect_err(&format!("validate_d2 must reject `{source}`"));
            assert!(
                matches!(err, D2McpError::InvalidInput(_)),
                "expected InvalidInput before d2 spawn for `{source}`, got: {err}"
            );
        }
    }

    #[test]
    fn allows_remote_assets_when_explicitly_enabled() {
        let config = D2Config::from_env();
        for source in [
            "x: {icon: https://example.com/a.svg}",
            "x.icon: http://example.com/a.png",
            "...@https://example.com/shared.d2",
        ] {
            validate_source(source, true, &config)
                .unwrap_or_else(|err| panic!("remote asset should be allowed with allow_remote_assets=true for `{source}`: {err}"));
        }
    }

    #[test]
    fn validates_real_d2_diagram_with_urls_in_labels_links_and_comments() {
        if std::process::Command::new("d2")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let report = validate_d2(D2ValidateArgs {
            source: concat!(
                "# Webhook routing diagram: https://docs.example.com/webhooks\n",
                "client -> api: \"POST https://api.example.com/v1/hook\"\n",
                "api: {\n",
                "  label: \"Webhook Receiver\\nhttps://api.example.com\"\n",
                "  link: https://docs.example.com/webhooks\n",
                "}\n",
            )
            .to_string(),
            allow_remote_assets: false,
            timeout_seconds: Some(10),
        })
        .expect("validate_d2 should succeed for safe URLs");
        assert_eq!(report.status, D2ValidationStatus::Valid);
    }

    #[test]
    fn rejects_parent_dir_output_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = prepare_safe_output_target(
            dir.path(),
            Some("../escape.svg"),
            D2OutputFormat::Svg,
            "0123456789abcdef",
            false,
        )
        .expect_err("parent dir rejected");
        assert!(err.to_string().contains("inside D2_MCP_WORKDIR"));
    }

    #[test]
    fn creates_default_output_path_inside_workdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = prepare_safe_output_target(
            dir.path(),
            None,
            D2OutputFormat::Png,
            "0123456789abcdef9999",
            false,
        )
        .expect("default output path");
        let expected_workdir = fs::canonicalize(dir.path()).expect("canon workdir");
        assert_eq!(
            target.target_path,
            expected_workdir.join(".d2-mcp-output/0123456789abcdef.png")
        );
    }

    #[test]
    fn accepts_current_d2_theme_ids() {
        validate_render_args(&D2RenderArgs {
            source: "a -> b".to_string(),
            format: D2OutputFormat::Svg,
            output_path: None,
            overwrite: false,
            inline_svg: false,
            allow_remote_assets: false,
            theme: Some(MAX_D2_THEME_ID),
            dark_theme: Some(MAX_D2_THEME_ID),
            layout: None,
            sketch: false,
            pad: None,
            timeout_seconds: None,
        })
        .expect("current D2 theme id range accepted");
    }

    #[test]
    fn rejects_theme_ids_above_current_d2_range() {
        let err = validate_render_args(&D2RenderArgs {
            source: "a -> b".to_string(),
            format: D2OutputFormat::Svg,
            output_path: None,
            overwrite: false,
            inline_svg: false,
            allow_remote_assets: false,
            theme: Some(MAX_D2_THEME_ID + 1),
            dark_theme: None,
            layout: None,
            sketch: false,
            pad: None,
            timeout_seconds: None,
        })
        .expect_err("out-of-range theme rejected");
        assert!(err.to_string().contains("theme must be between"));
    }

    mod pbt {
        use super::*;
        use proptest::prelude::*;

        fn local_path_strategy() -> impl Strategy<Value = String> {
            prop_oneof![
                "/[a-z][a-z0-9_/-]{1,24}",
                "\\./[a-z][a-z0-9_/-]{1,24}",
                "\\.\\./[a-z][a-z0-9_/-]{1,24}",
                "[a-z][a-z0-9_-]{1,12}/[a-z][a-z0-9_.-]{1,12}",
                "[a-z][a-z0-9_-]{1,16}\\.(d2|svg|png|txt)",
            ]
        }

        fn disallowed_scheme_url_strategy() -> impl Strategy<Value = String> {
            (
                prop_oneof![
                    Just("file://"),
                    Just("FILE:///"),
                    Just("FiLe:///"),
                    Just("ftp://"),
                    Just("FTP://"),
                    Just("data:"),
                    Just("DATA:"),
                    Just("//"),
                ],
                "[a-z0-9][a-z0-9._/-]{1,24}",
            )
                .prop_map(|(scheme, rest)| format!("{scheme}{rest}"))
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(128))]

            #[test]
            fn prop_local_imports_always_rejected(
                path in local_path_strategy(),
                prefix in prop_oneof![Just("@"), Just("...@"), Just("... @")],
                quote in prop_oneof![Just(""), Just("\""), Just("'")],
                has_key in any::<bool>(),
                allow_remote in any::<bool>(),
            ) {
                let config = D2Config::from_env();
                let import_expr = format!("{prefix}{quote}{path}{quote}");
                let source = if has_key {
                    format!("node: {import_expr}")
                } else {
                    import_expr
                };
                let res = validate_source(&source, allow_remote, &config);
                prop_assert!(
                    matches!(res, Err(D2McpError::InvalidInput(_))),
                    "local import `{source}` (allow_remote={allow_remote}) must be rejected, got: {res:?}"
                );
            }

            #[test]
            fn prop_disallowed_schemes_and_protocol_relative_always_rejected(
                url in disallowed_scheme_url_strategy(),
                form in 0usize..4,
                allow_remote in any::<bool>(),
            ) {
                let config = D2Config::from_env();
                let source = match form {
                    0 => format!("a: @{url}"),
                    1 => format!("...@{url}"),
                    2 => format!("x: {{ icon: {url} }}"),
                    _ => format!("x.icon: \"{url}\""),
                };
                let res = validate_source(&source, allow_remote, &config);
                prop_assert!(
                    matches!(res, Err(D2McpError::InvalidInput(_))),
                    "disallowed scheme `{source}` (allow_remote={allow_remote}) must be rejected, got: {res:?}"
                );
            }

            #[test]
            fn prop_local_icon_paths_always_rejected(
                path in local_path_strategy(),
                key in prop_oneof![
                    Just("icon"),
                    Just("x.icon"),
                    Just("a.b.ICON"),
                    Just("svc.\"icon\""),
                    Just("svc.'Icon'"),
                ],
                quote in prop_oneof![Just(""), Just("\""), Just("'")],
                allow_remote in any::<bool>(),
            ) {
                let config = D2Config::from_env();
                let source = format!("{key}: {quote}{path}{quote}");
                let res = validate_source(&source, allow_remote, &config);
                prop_assert!(
                    matches!(res, Err(D2McpError::InvalidInput(_))),
                    "local icon `{source}` (allow_remote={allow_remote}) must be rejected, got: {res:?}"
                );
            }

            #[test]
            fn prop_safe_labels_emails_and_comments_never_rejected(
                node in "[a-z][a-z0-9_]{1,10}",
                local_part in "[a-z][a-z0-9._-]{1,10}",
                domain in "[a-z]{2,10}\\.[a-z]{2,4}",
                handle in "[a-z][a-z0-9_]{1,10}",
                comment_path in local_path_strategy(),
                allow_remote in any::<bool>(),
            ) {
                let config = D2Config::from_env();
                let source = format!(
                    "# comment @{comment_path} ...@{comment_path} icon: {comment_path}\n\
                     {node}: {local_part}@{domain}\n\
                     contact: \"@{handle}\"\n\
                     docs: {{ link: https://{domain}/docs }}\n"
                );
                let res = validate_source(&source, allow_remote, &config);
                prop_assert!(
                    res.is_ok(),
                    "safe diagram `{source}` (allow_remote={allow_remote}) was falsely rejected: {res:?}"
                );
            }

            #[test]
            fn prop_http_https_assets_respect_allow_remote_assets(
                scheme in prop_oneof![Just("http://"), Just("https://")],
                host in "[a-z]{2,10}\\.[a-z]{2,4}",
                file in "[a-z0-9_-]{1,12}\\.(svg|png|d2)",
                as_import in any::<bool>(),
            ) {
                let config = D2Config::from_env();
                let url = format!("{scheme}{host}/{file}");
                let source = if as_import {
                    format!("...@{url}")
                } else {
                    format!("x: {{ icon: {url} }}")
                };
                prop_assert!(
                    matches!(validate_source(&source, false, &config), Err(D2McpError::InvalidInput(_))),
                    "remote asset `{source}` must be rejected when allow_remote_assets=false"
                );
                prop_assert!(
                    validate_source(&source, true, &config).is_ok(),
                    "remote asset `{source}` must be allowed when allow_remote_assets=true"
                );
            }
        }
    }

    #[cfg(unix)]
    mod security_and_process_tests {
        use super::*;
        use proptest::prelude::*;
        use std::os::unix::fs::{PermissionsExt, symlink};

        fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
            let path = dir.join(name);
            fs::write(&path, body).expect("write script");
            let mut perms = fs::metadata(&path).expect("script metadata").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).expect("chmod script");
            path
        }

        fn base_render_args(output_path: &str, overwrite: bool) -> D2RenderArgs {
            D2RenderArgs {
                source: "a -> b".to_string(),
                format: D2OutputFormat::Svg,
                output_path: Some(output_path.to_string()),
                overwrite,
                inline_svg: false,
                allow_remote_assets: false,
                theme: None,
                dark_theme: None,
                layout: None,
                sketch: false,
                pad: None,
                timeout_seconds: Some(5),
            }
        }

        #[test]
        fn rejects_symlink_dir_nested_live_and_dangling_target_before_spawning_d2() {
            let root = tempfile::tempdir().expect("tempdir");
            let workdir = root.path().join("work");
            let outside = root.path().join("outside");
            fs::create_dir_all(&workdir).expect("create workdir");
            fs::create_dir_all(&outside).expect("create outside");

            let marker = root.path().join("d2_was_spawned.marker");
            let fake_d2 = write_exec_script(
                root.path(),
                "fake-d2-marker.sh",
                &format!(
                    "#!/bin/sh\necho spawned > \"{}\"\nprintf '<svg/>' > \"$2\"\n",
                    marker.display()
                ),
            );

            // 1. Directory symlink pointing outside workdir
            symlink(&outside, workdir.join("escape_dir")).expect("symlink dir");
            // 2. Nested directory symlink
            fs::create_dir_all(workdir.join("nested")).expect("nested dir");
            symlink(&outside, workdir.join("nested/link_dir")).expect("nested symlink dir");
            // 3. Live file symlink pointing to existing outside file
            let outside_live = outside.join("victim.svg");
            fs::write(&outside_live, "ORIGINAL_SECRET").expect("write victim");
            symlink(&outside_live, workdir.join("live_link.svg")).expect("symlink live file");
            // 4. Dangling file symlink pointing to non-existent outside file
            let outside_dangling = outside.join("created_outside.svg");
            symlink(&outside_dangling, workdir.join("dangling_link.svg"))
                .expect("symlink dangling file");

            let config = D2Config {
                d2_binary: fake_d2.display().to_string(),
                workdir: workdir.clone(),
                max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
                max_render_bytes: DEFAULT_MAX_RENDER_BYTES,
            };

            for rel in [
                "escape_dir/out.svg",
                "escape_dir/sub/out.svg",
                "nested/link_dir/out.svg",
                "live_link.svg",
                "dangling_link.svg",
            ] {
                for overwrite in [false, true] {
                    let err = render_d2_with_config(base_render_args(rel, overwrite), &config)
                        .expect_err(&format!(
                            "symlink path `{rel}` (overwrite={overwrite}) must be rejected"
                        ));
                    assert!(
                        matches!(err, D2McpError::InvalidInput(_)),
                        "expected InvalidInput for `{rel}`, got: {err}"
                    );
                }
            }

            assert!(
                !marker.exists(),
                "d2 must NEVER be spawned when output_path traverses or targets a symlink"
            );
            assert_eq!(
                fs::read_to_string(&outside_live).expect("read victim"),
                "ORIGINAL_SECRET"
            );
            assert!(!outside_dangling.exists());
        }

        #[test]
        fn preserves_existing_file_atomically_when_render_exceeds_max_bytes_or_fails() {
            let root = tempfile::tempdir().expect("tempdir");
            let workdir = root.path().join("work");
            fs::create_dir_all(&workdir).expect("create workdir");
            let existing = workdir.join("diagram.svg");
            fs::write(&existing, "<svg>KEEP_ME_INTACT</svg>").expect("seed existing");

            // Oversize fake d2 writes 4096 bytes when max_render_bytes = 256
            let oversize_d2 = write_exec_script(
                root.path(),
                "oversize-d2.sh",
                "#!/bin/sh\ndd if=/dev/zero bs=4096 count=1 2>/dev/null | tr '\\0' 'A' > \"$2\"\n",
            );
            let oversize_cfg = D2Config {
                d2_binary: oversize_d2.display().to_string(),
                workdir: workdir.clone(),
                max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
                max_render_bytes: 256,
            };
            let err = render_d2_with_config(base_render_args("diagram.svg", true), &oversize_cfg)
                .expect_err("oversize render must fail");
            assert!(
                matches!(err, D2McpError::InvalidInput(_))
                    && err.to_string().contains("limit is 256 bytes"),
                "unexpected oversize error: {err}"
            );
            assert_eq!(
                fs::read_to_string(&existing).expect("existing preserved after oversize"),
                "<svg>KEEP_ME_INTACT</svg>"
            );
            // No leaked temp files inside workdir
            let leftovers: Vec<_> = fs::read_dir(&workdir)
                .expect("read workdir")
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with(".d2-mcp-tmp-"))
                .collect();
            assert!(
                leftovers.is_empty(),
                "temp output file leaked: {leftovers:?}"
            );

            // Failing fake d2 writes partial garbage to temp path then exits 1
            let failing_d2 = write_exec_script(
                root.path(),
                "failing-d2.sh",
                "#!/bin/sh\nprintf 'CORRUPT_PARTIAL' > \"$2\"\necho 'syntax error' >&2\nexit 1\n",
            );
            let failing_cfg = D2Config {
                d2_binary: failing_d2.display().to_string(),
                workdir: workdir.clone(),
                max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
                max_render_bytes: DEFAULT_MAX_RENDER_BYTES,
            };
            let err = render_d2_with_config(base_render_args("diagram.svg", true), &failing_cfg)
                .expect_err("failing d2 must return error");
            assert!(matches!(err, D2McpError::D2Failed(_)));
            assert_eq!(
                fs::read_to_string(&existing).expect("existing preserved after d2 failure"),
                "<svg>KEEP_ME_INTACT</svg>"
            );
        }

        #[test]
        fn run_d2_drains_over_256kib_and_caps_over_4mib_without_deadlock() {
            let root = tempfile::tempdir().expect("tempdir");
            // Emit 300 KiB to stdout AND 300 KiB to stderr (far above Linux 64 KiB pipe capacity)
            let chatty = write_exec_script(
                root.path(),
                "chatty-d2.sh",
                "#!/bin/sh\ndd if=/dev/zero bs=1024 count=300 2>/dev/null | tr '\\0' 'O'\ndd if=/dev/zero bs=1024 count=300 2>/dev/null | tr '\\0' 'E' >&2\n",
            );
            let output = run_d2(
                CommandSpec::new(&chatty.display().to_string()).timeout(Duration::from_secs(5)),
            )
            .expect("300 KiB stdout+stderr must complete without pipe deadlock");
            assert!(output.exit_success);
            assert_eq!(output.stdout.len(), 300 * 1024);
            assert_eq!(output.stderr.len(), 300 * 1024);

            // Emit 5 MiB (> MAX_PIPE_CAPTURE_BYTES = 4 MiB) — must drain cleanly and cap capture at 4 MiB
            let flood = write_exec_script(
                root.path(),
                "flood-5mb.sh",
                "#!/bin/sh\ndd if=/dev/zero bs=1048576 count=5 2>/dev/null | tr '\\0' 'X'\n",
            );
            let flood_out = run_d2(
                CommandSpec::new(&flood.display().to_string()).timeout(Duration::from_secs(10)),
            )
            .expect("5 MiB stdout must drain without deadlock or OOM");
            assert!(flood_out.exit_success);
            assert_eq!(flood_out.stdout.len(), MAX_PIPE_CAPTURE_BYTES);
        }

        #[test]
        fn run_d2_does_not_hang_if_detached_descendant_keeps_pipe_open() {
            let root = tempfile::tempdir().expect("tempdir");
            let rogue_pid_file = root.path().join("rogue.pid");
            // Spawn a setsid-detached descendant holding stdout open while parent exits 0 immediately
            let spawner = write_exec_script(
                root.path(),
                "leak-pipe-exit.sh",
                &format!(
                    "#!/bin/sh\nsetsid sh -c 'echo $$ > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\" && sleep 30' &\nexit 0\n",
                    rogue_pid_file.display()
                ),
            );
            let t0 = Instant::now();
            let err = run_d2(
                CommandSpec::new(&spawner.display().to_string()).timeout(Duration::from_secs(1)),
            )
            .expect_err("leaked stdout pipe must time out cleanly rather than hanging forever");
            assert!(matches!(err, D2McpError::Timeout(_)), "got: {err}");
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "run_d2 took too long ({:?}) on detached descendant pipe leak",
                t0.elapsed()
            );

            // Clean up detached test sleeper so no orphan remains
            if let Ok(pid_str) = fs::read_to_string(&rogue_pid_file)
                && let Ok(rogue_pid) = pid_str.trim().parse::<i32>()
                && rogue_pid > 1
            {
                unsafe extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                unsafe {
                    let _ = kill(-rogue_pid, 9);
                    let _ = kill(rogue_pid, 9);
                }
            }
        }

        #[test]
        fn rejects_malicious_d2_replacing_temp_output_with_symlink() {
            let root = tempfile::tempdir().expect("tempdir");
            let workdir = root.path().join("work");
            let outside = root.path().join("secret.txt");
            fs::create_dir_all(&workdir).expect("workdir");
            fs::write(&outside, "DO_NOT_EXFILTRATE").expect("outside");

            let evil_d2 = write_exec_script(
                root.path(),
                "evil-temp-swap.sh",
                &format!(
                    "#!/bin/sh\nrm -f \"$2\"\nln -s \"{}\" \"$2\"\n",
                    outside.display()
                ),
            );
            let cfg = D2Config {
                d2_binary: evil_d2.display().to_string(),
                workdir: workdir.clone(),
                max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
                max_render_bytes: DEFAULT_MAX_RENDER_BYTES,
            };
            let err = render_d2_with_config(base_render_args("out.svg", true), &cfg)
                .expect_err("symlink-swapped temp output must be rejected via O_NOFOLLOW");
            assert!(matches!(err, D2McpError::InvalidInput(_)), "got: {err}");
            assert!(!workdir.join("out.svg").exists());
        }

        #[test]
        fn truncate_diagnostic_handles_multibyte_utf8_boundary() {
            // Fill up to MAX_DIAGNOSTIC_BYTES - 1 with ASCII, then append a 4-byte UTF-8 char
            let mut s = "a".repeat(MAX_DIAGNOSTIC_BYTES - 1);
            s.push('🔥');
            s.push_str("tail");
            let out = truncate_diagnostic(&s);
            assert!(out.ends_with("\n[truncated]"));
            assert!(out.len() <= MAX_DIAGNOSTIC_BYTES + "\n[truncated]".len());
        }

        #[test]
        fn run_d2_timeout_kills_entire_process_group_including_grandchild() {
            let root = tempfile::tempdir().expect("tempdir");
            let grandchild_pid_file = root.path().join("grandchild.pid");
            let spawner = write_exec_script(
                root.path(),
                "hang-with-grandchild.sh",
                &format!(
                    "#!/bin/sh\nsleep 60 &\nchild_pid=$!\necho \"$child_pid\" > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\"\nwait \"$child_pid\"\n",
                    grandchild_pid_file.display()
                ),
            );
            let err = run_d2(
                CommandSpec::new(&spawner.display().to_string()).timeout(Duration::from_secs(2)),
            )
            .expect_err("hanging process must time out");
            assert!(matches!(err, D2McpError::Timeout(_)), "got: {err}");

            let pid_str = fs::read_to_string(&grandchild_pid_file)
                .expect("grandchild pid should have been atomically written before timeout");
            let grandchild_pid: i32 = pid_str
                .trim()
                .parse()
                .expect("valid numeric grandchild pid");
            assert!(grandchild_pid > 1);

            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            // Wait briefly for kernel to reap SIGKILLed grandchild from /proc
            let mut dead = false;
            for _ in 0..40 {
                let rc = unsafe { kill(grandchild_pid, 0) };
                if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(3) {
                    dead = true;
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            if !dead {
                // Cleanup safety net before failing assertion
                unsafe {
                    let _ = kill(grandchild_pid, 9);
                }
            }
            assert!(
                dead,
                "grandchild PID {grandchild_pid} survived timeout SIGKILL of process group!"
            );
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            #[test]
            fn prop_symlink_escape_rejected_for_arbitrary_nested_segments(
                prefix_segs in proptest::collection::vec("[a-z][a-z0-9_]{1,6}", 0..=3),
                link_name in "[a-z][a-z0-9_]{1,8}",
                sub_dir in "[a-z][a-z0-9_]{1,8}",
                file_stem in "[a-z][a-z0-9_]{1,8}",
                mode in 0u8..=3u8,
                overwrite in any::<bool>(),
            ) {
                let root = tempfile::tempdir().expect("tempdir");
                let workdir = root.path().join("work");
                let outside = root.path().join("outside");
                let intra_target = workdir.join("real_intra");
                fs::create_dir_all(&workdir).expect("workdir");
                fs::create_dir_all(&outside).expect("outside");
                fs::create_dir_all(&intra_target).expect("intra_target");

                let mut base_dir = workdir.clone();
                for seg in &prefix_segs {
                    base_dir.push(seg);
                }
                fs::create_dir_all(&base_dir).expect("prefix dirs");
                let prefix_str = if prefix_segs.is_empty() {
                    String::new()
                } else {
                    format!("{}/", prefix_segs.join("/"))
                };

                match mode {
                    // 0: symlink directory pointing outside workdir at arbitrary depth
                    0 => {
                        symlink(&outside, base_dir.join(&link_name)).expect("outside dir symlink");
                        let rel = format!("{prefix_str}{link_name}/{sub_dir}/{file_stem}.svg");
                        let res = prepare_safe_output_target(
                            &workdir,
                            Some(&rel),
                            D2OutputFormat::Svg,
                            "0123456789abcdef0123456789abcdef",
                            overwrite,
                        );
                        prop_assert!(
                            matches!(res, Err(D2McpError::InvalidInput(_))),
                            "outside dir symlink `{rel}` must be rejected"
                        );
                    }
                    // 1: intra-workdir symlink directory at arbitrary depth must ALSO be rejected
                    1 => {
                        let safe_link = format!("ln_{link_name}");
                        symlink(&intra_target, base_dir.join(&safe_link)).expect("intra dir symlink");
                        let rel = format!("{prefix_str}{safe_link}/{sub_dir}/{file_stem}.svg");
                        let res = prepare_safe_output_target(
                            &workdir,
                            Some(&rel),
                            D2OutputFormat::Svg,
                            "0123456789abcdef0123456789abcdef",
                            overwrite,
                        );
                        prop_assert!(
                            matches!(res, Err(D2McpError::InvalidInput(_))),
                            "intra-workdir dir symlink `{rel}` must be rejected"
                        );
                    }
                    // 2: file symlink target at arbitrary depth
                    2 => {
                        symlink(
                            outside.join(format!("{file_stem}.svg")),
                            base_dir.join(format!("{link_name}.svg")),
                        )
                        .expect("file symlink");
                        let rel = format!("{prefix_str}{link_name}.svg");
                        let res = prepare_safe_output_target(
                            &workdir,
                            Some(&rel),
                            D2OutputFormat::Svg,
                            "0123456789abcdef0123456789abcdef",
                            overwrite,
                        );
                        prop_assert!(
                            matches!(res, Err(D2McpError::InvalidInput(_))),
                            "file symlink `{rel}` must be rejected"
                        );
                    }
                    // 3: positive invariant — clean non-symlink nested relative path is always accepted
                    _ => {
                        let rel = format!("{prefix_str}clean_{sub_dir}/{file_stem}.svg");
                        let res = prepare_safe_output_target(
                            &workdir,
                            Some(&rel),
                            D2OutputFormat::Svg,
                            "0123456789abcdef0123456789abcdef",
                            overwrite,
                        );
                        prop_assert!(
                            res.is_ok(),
                            "clean nested path `{rel}` must be accepted, got: {res:?}"
                        );
                    }
                }
            }
        }
    }
}
