mod mcp;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt, fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tempfile::NamedTempFile;
use wait_timeout::ChildExt;

pub use mcp::D2McpServer;

const DEFAULT_MAX_SOURCE_BYTES: usize = 1024 * 1024;
const DEFAULT_MAX_RENDER_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 20;
const MAX_TIMEOUT_SECONDS: u64 = 120;
const MAX_DIAGNOSTIC_BYTES: usize = 32 * 1024;
const MAX_INLINE_SVG_BYTES: usize = 256 * 1024;
const MAX_D2_THEME_ID: i64 = 303;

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
    validate_source(&args.source, args.allow_remote_assets, &config)?;
    validate_render_args(&args)?;
    let timeout = timeout_from_args(args.timeout_seconds)?;
    let input = source_tempfile(&args.source)?;
    let source_sha256 = sha256_hex(args.source.as_bytes());
    let output_path = resolve_output_path(
        &config.workdir,
        args.output_path.as_deref(),
        args.format,
        &source_sha256,
    )?;
    if output_path.exists() && !args.overwrite {
        return Err(D2McpError::InvalidInput(format!(
            "output path already exists: {}; pass overwrite=true or choose a different relative output_path",
            relative_display(&config.workdir, &output_path)
        )));
    }
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let start = std::time::Instant::now();
    let mut spec = CommandSpec::new(&config.d2_binary)
        .arg(input.path())
        .arg(&output_path)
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
    let rendered = fs::read(&output_path)?;
    if rendered.len() > config.max_render_bytes {
        let _ = fs::remove_file(&output_path);
        return Err(D2McpError::InvalidInput(format!(
            "rendered output is {} bytes, limit is {} bytes",
            rendered.len(),
            config.max_render_bytes
        )));
    }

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
        output_path: relative_display(&config.workdir, &output_path),
        output_bytes: usize_to_i64(rendered.len()),
        output_sha256: sha256_hex(&rendered),
        inline_svg,
        elapsed_ms: u128_to_i64(start.elapsed().as_millis()),
        d2_version: d2_version(&config.d2_binary),
        diagnostics: diagnostics_from(&output),
    })
}

#[derive(Debug, Clone)]
struct D2Config {
    d2_binary: String,
    workdir: PathBuf,
    max_source_bytes: usize,
    max_render_bytes: usize,
}

impl D2Config {
    fn from_env() -> Self {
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

fn resolve_output_path(
    workdir: &Path,
    output_path: Option<&str>,
    format: D2OutputFormat,
    source_sha256: &str,
) -> Result<PathBuf, D2McpError> {
    let relative_path = output_path.map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(".d2-mcp-output").join(format!(
            "{}.{}",
            &source_sha256[..16],
            format.extension()
        ))
    });
    validate_relative_path(&relative_path)?;
    Ok(workdir.join(relative_path))
}

fn validate_relative_path(path: &Path) -> Result<(), D2McpError> {
    if path.as_os_str().is_empty() {
        return Err(D2McpError::InvalidInput("output_path is empty".to_string()));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(D2McpError::InvalidInput(
                    "output_path must be relative and stay inside D2_MCP_WORKDIR".to_string(),
                ));
            }
        }
    }
    Ok(())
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

fn run_d2(spec: CommandSpec) -> Result<CommandOutput, D2McpError> {
    let mut child = Command::new(&spec.program)
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| D2McpError::Backend(format!("failed to start {}: {err}", spec.program)))?;

    match child.wait_timeout(spec.timeout)? {
        Some(_) => {
            let output = child.wait_with_output()?;
            Ok(CommandOutput {
                exit_success: output.status.success(),
                stdout: output.stdout,
                stderr: output.stderr,
            })
        }
        None => {
            let _ = child.kill();
            let _ = child.wait();
            Err(D2McpError::Timeout(format!(
                "d2 exceeded {}s timeout",
                spec.timeout.as_secs()
            )))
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
    let mut truncated = text[..MAX_DIAGNOSTIC_BYTES].to_string();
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
        let err = resolve_output_path(
            Path::new("/tmp/work"),
            Some("../escape.svg"),
            D2OutputFormat::Svg,
            "0123456789abcdef",
        )
        .expect_err("parent dir rejected");
        assert!(err.to_string().contains("inside D2_MCP_WORKDIR"));
    }

    #[test]
    fn creates_default_output_path_inside_workdir() {
        let path = resolve_output_path(
            Path::new("/tmp/work"),
            None,
            D2OutputFormat::Png,
            "0123456789abcdef9999",
        )
        .expect("default output path");
        assert_eq!(
            path,
            Path::new("/tmp/work/.d2-mcp-output/0123456789abcdef.png")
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
}
