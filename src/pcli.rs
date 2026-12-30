//! Runs pcli2 on behalf of MCP tool calls.
//!
//! Tool schemas and argument mapping live in [`crate::tools`]; this module
//! handles process execution, output capture, and the few tools that need
//! server-side handling (thumbnails and the thumbnail cache).

use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::PathBuf,
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tracing::{debug, info, warn};

use crate::compact;
use crate::thumbnail::ThumbnailCache;
use crate::tools::{
    TOOLS, ToolSpec, build_args, check_known_args, find_tool, resolve_legacy_list, schema,
};

pub const PCLI2_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);
pub const MAX_PCLI2_OUTPUT_BYTES: usize = 200 * 1024 * 1024;
/// Warnings shown per result. A folder match can warn once per asset.
const MAX_WARNINGS: usize = 20;
pub const PCLI2_BIN_ENV: &str = "PCLI2_BIN";

/// Environment applied to every pcli2 child process so it behaves well when
/// driven by a server: never prompt, no ANSI colour, no update-check chatter,
/// machine-readable errors on stderr, and machine-readable JSON output.
///
/// `PCLI2_FORMAT=json` makes pcli2 default to JSON for every `--format` it
/// accepts, which is the machine-friendly format LLM clients consume. An
/// explicit `--format` argument always overrides this default (for example a
/// `format=xlsx` report export).
///
/// `PCLI2_SAFE_CSV=1` guards pcli2's CSV output against spreadsheet formula
/// injection (a cell beginning with `=`, `+`, `-`, `@`, tab or carriage
/// return is quoted), so the occasional CSV a tool emits is safe to open.
pub const PCLI2_CHILD_ENV: &[(&str, &str)] = &[
    ("PCLI2_NO_INPUT", "1"),
    ("PCLI2_NO_COLOR", "1"),
    ("PCLI2_NO_UPDATE_CHECK", "1"),
    ("PCLI2_ERROR_FORMAT", "json"),
    ("PCLI2_FORMAT", "json"),
    ("PCLI2_SAFE_CSV", "1"),
];

/// pcli2 flags whose value is a credential secret. The value is forwarded to
/// the pcli2 child via the environment (pcli2 prefers `PCLI2_CLIENT_SECRET`
/// over the flag) and removed from the argv we spawn and log, so the secret
/// never appears in a process list or in the execution log.
const SECRET_FLAGS: &[(&str, &str)] = &[("--client-secret", "PCLI2_CLIENT_SECRET")];

/// Splits a built argv into the argv to hand to pcli2 (secrets removed) and the
/// extra `(env_key, value)` pairs to inject into the child environment.
///
/// A `--client-secret <value>` pair becomes a `PCLI2_CLIENT_SECRET` env var and
/// is dropped from argv; every other argument passes through untouched, so a
/// secret is set by environment rather than appearing on the command line.
pub fn forward_secrets(argv: &[String]) -> (Vec<String>, Vec<(&'static str, String)>) {
    let mut out: Vec<String> = Vec::with_capacity(argv.len());
    let mut env: Vec<(&'static str, String)> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        match SECRET_FLAGS.iter().find(|(flag, _)| *flag == argv[i]) {
            Some((_, env_key)) if i + 1 < argv.len() => {
                env.push((*env_key, argv[i + 1].clone()));
                i += 2;
            }
            Some(_) => {
                out.push(argv[i].clone());
                i += 1;
            }
            None => {
                out.push(argv[i].clone());
                i += 1;
            }
        }
    }
    (out, env)
}

/// A tool result that reports a failed or refused execution to the model as
/// `isError` content, so it can read the message and self-correct (retry with
/// different inputs) instead of the client surfacing a hard JSON-RPC error.
pub fn error_result(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

const TOOL_LEGACY_LIST: &str = "pcli2";
const TOOL_ASSET_THUMBNAIL: &str = "pcli2_asset_thumbnail";
const TOOL_THUMBNAIL_CACHE_CLEANUP: &str = "pcli2_thumbnail_cache_cleanup";

pub fn tool_list() -> Vec<Value> {
    TOOLS.iter().map(schema).collect()
}

pub async fn call_tool(
    params: Value,
    thumbnail_cache: Option<&ThumbnailCache>,
) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing tool name".to_string())?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    match name {
        TOOL_LEGACY_LIST => tool_result(run_legacy_list(args).await?),
        TOOL_ASSET_THUMBNAIL => {
            let (bytes, warnings) = run_asset_thumbnail(args, thumbnail_cache).await?;
            Ok(with_warnings(image_result(&bytes), &warnings))
        }
        TOOL_THUMBNAIL_CACHE_CLEANUP => {
            let spec = find_tool(name).expect("cleanup tool exists");
            check_known_args(spec, &args)?;
            let Some(cache) = thumbnail_cache else {
                return text_result("Thumbnail cache is not available".to_string());
            };
            match cache.cleanup_expired() {
                Ok(count) => text_result(format!("Cleaned up {} expired thumbnail(s)", count)),
                Err(err) => Err(format!("Thumbnail cache cleanup failed: {}", err)),
            }
        }
        _ => {
            let spec = find_tool(name).ok_or_else(|| format!("Unknown tool '{}'", name))?;
            let args = normalize_args(spec, args);
            if !spec.returns_matches() {
                return tool_result(run_spec(spec, &args).await?);
            }
            let options = compact::Options::from_args(&args, spec.server_limit())?;
            let mut output = run_spec(spec, &args).await?;
            let (stdout, note) = options.apply(output.stdout);
            output.stdout = stdout;
            output.warnings.splice(0..0, note);
            tool_result(output)
        }
    }
}

/// A text tool result. When the pcli2 output is valid JSON it is also exposed
/// as `structuredContent`, so clients can consume it structurally, while the
/// serialized JSON stays in the text content for compatibility.
///
/// pcli2 warnings follow as a second text block. They can change what the result
/// means (a match list cut off at its limit), and clients that prefer
/// `structuredContent` do not show the text blocks, so it is left out when there
/// are warnings.
fn tool_result(output: Output) -> Result<Value, String> {
    let Output {
        stdout: text,
        warnings,
    } = output;
    let mut result = json!({
        "content": [{
            "type": "text",
            "text": text
        }]
    });
    // `text` was moved into the `json!` above; read it back out to parse.
    if warnings.is_empty()
        && let Some(text) = result["content"][0]["text"].as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
    {
        result["structuredContent"] = parsed;
    }
    Ok(with_warnings(result, &warnings))
}

/// Appends pcli2's warnings, if any, to a tool result as one text block.
fn with_warnings(mut result: Value, warnings: &[String]) -> Value {
    if warnings.is_empty() {
        return result;
    }
    let mut text = String::from("Completed with warnings:");
    for warning in warnings.iter().take(MAX_WARNINGS) {
        text.push_str("\n- ");
        text.push_str(warning);
    }
    if warnings.len() > MAX_WARNINGS {
        text.push_str(&format!(
            "\n- ... and {} more warnings",
            warnings.len() - MAX_WARNINGS
        ));
    }
    if let Some(content) = result["content"].as_array_mut() {
        content.push(json!({ "type": "text", "text": text }));
    }
    result
}

/// Native MCP image content: the thumbnail as a base64 PNG `image` block.
fn image_result(bytes: &[u8]) -> Value {
    json!({
        "content": [{
            "type": "image",
            "data": BASE64_STANDARD.encode(bytes),
            "mimeType": "image/png"
        }]
    })
}

fn text_result(text: String) -> Result<Value, String> {
    Ok(json!({
        "content": [{
            "type": "text",
            "text": text
        }]
    }))
}

/// Backward-compatible argument aliases.
fn normalize_args(spec: &ToolSpec, mut args: Value) -> Value {
    if spec.name == "pcli2_tenant_use"
        && let Some(obj) = args.as_object_mut()
        && !obj.contains_key("name")
        && let Some(alias) = obj.get("tenant_name").cloned()
    {
        obj.insert("name".to_string(), alias);
    }
    args
}

fn label_for(spec: &ToolSpec) -> String {
    if spec.command.is_empty() {
        "pcli2".to_string()
    } else {
        format!("pcli2 {}", spec.command.join(" "))
    }
}

async fn run_spec(spec: &ToolSpec, args: &Value) -> Result<Output, String> {
    let argv = build_args(spec, args)?;
    // Login credentials are local schema fields. Never infer them from
    // flattened argv, where an argument value can look like a flag.
    let mut env = Vec::new();
    if spec.name == "pcli2_auth_login" {
        env.push((
            "PCLI2_CLIENT_SECRET",
            crate::tools::parse_string("client_secret", &args["client_secret"])?,
        ));
    }
    execute_command(argv, &label_for(spec), env).await
}

/// The original combined `pcli2` tool: `resource` picks folder or asset listing.
async fn run_legacy_list(args: Value) -> Result<Output, String> {
    let (spec, args) = resolve_legacy_list(args)?;
    run_spec(spec, &args).await
}

async fn run_asset_thumbnail(
    args: Value,
    thumbnail_cache: Option<&ThumbnailCache>,
) -> Result<(Vec<u8>, Vec<String>), String> {
    let spec = find_tool(TOOL_ASSET_THUMBNAIL).expect("thumbnail tool exists");
    let mut argv = build_args(spec, &args)?;
    let temp_path = temp_thumbnail_path()?;
    let temp_path_str = temp_path
        .to_str()
        .ok_or_else(|| "Failed to build temporary thumbnail path".to_string())?;
    argv.push("--output".to_string());
    argv.push(temp_path_str.to_string());
    let output = execute_command(argv, &label_for(spec), Vec::new()).await?;

    let bytes_result =
        fs::read(&temp_path).map_err(|err| format!("Failed to read thumbnail output: {}", err));
    let _ = fs::remove_file(&temp_path);
    let bytes = bytes_result?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("Thumbnail output was not a valid PNG file.".to_string());
    }

    // Best-effort: also cache the thumbnail so the `/thumbnail/:cache_key` HTTP
    // endpoint can serve it. The MCP response is native image content regardless,
    // so a cache failure is logged, not fatal.
    if let Some(cache) = thumbnail_cache {
        let source = args
            .get("uuid")
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        if let Err(err) = cache.save_thumbnail(source, &bytes) {
            debug!("thumbnail cache save failed: {}", err);
        }
    }

    Ok((bytes, output.warnings))
}

fn temp_thumbnail_path() -> Result<PathBuf, String> {
    let mut path = env::temp_dir();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| format!("Failed to read system time: {}", err))?
        .as_millis();
    let pid = std::process::id();
    path.push(format!("pcli2-thumbnail-{}-{}.png", pid, timestamp));
    Ok(path)
}

// ---------------------------------------------------------------------------
// Convenience wrappers used by integration tests
// ---------------------------------------------------------------------------

pub async fn run_pcli2_tenant_list(args: Value) -> Result<String, String> {
    let spec = find_tool("pcli2_tenant_list").expect("tenant list tool exists");
    run_spec(spec, &args).await.map(|output| output.stdout)
}

pub async fn run_pcli2_version() -> Result<String, String> {
    let spec = find_tool("pcli2_version").expect("version tool exists");
    run_spec(spec, &Value::Null)
        .await
        .map(|output| output.stdout)
}

// ---------------------------------------------------------------------------
// Process execution
// ---------------------------------------------------------------------------

pub fn shell_escape_arg(arg: &str) -> String {
    let safe = arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '='));
    if safe && !arg.is_empty() {
        return arg.to_string();
    }

    if arg.is_empty() {
        return "''".to_string();
    }

    let mut escaped = String::from("'");
    for ch in arg.chars() {
        if ch == '\'' {
            escaped.push_str("'\"'\"'");
        } else {
            escaped.push(ch);
        }
    }
    escaped.push('\'');
    escaped
}

pub async fn read_limited<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = reader
            .read(&mut chunk)
            .await
            .map_err(|err| format!("Failed to read pcli2 {}: {}", label, err))?;
        if read == 0 {
            break;
        }
        if buf.len() + read > limit {
            return Err(format!(
                "pcli2 {} exceeded maximum output size of {} bytes",
                label, limit
            ));
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    Ok(buf)
}

/// Renders pcli2's stderr for humans. With `PCLI2_ERROR_FORMAT=json` each
/// line is a JSON object; anything that is not is passed through unchanged.
pub fn format_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line.trim())
                && let Some(message) = obj.get("message").and_then(|m| m.as_str())
            {
                let level = obj.get("level").and_then(|l| l.as_str()).unwrap_or("ERROR");
                return match obj.get("kind").and_then(|k| k.as_str()) {
                    Some(kind) => format!("{} ({}): {}", level, kind, message),
                    None => format!("{}: {}", level, message),
                };
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn run_pcli2_command(cmd_args: Vec<String>, label: &str) -> Result<String, String> {
    // Forward credential secrets to the child via the environment and drop them
    // from argv, so they never reach a process list or the execution log below.
    let (cmd_args, secret_env) = forward_secrets(&cmd_args);
    execute_command(cmd_args, label, secret_env)
        .await
        .map(|output| output.stdout)
}

/// What a successful pcli2 run produced.
struct Output {
    stdout: String,
    /// Warnings and non-fatal errors pcli2 wrote to stderr.
    warnings: Vec<String>,
}

/// The warnings in a successful run's stderr. pcli2 writes one JSON object per
/// line there (`PCLI2_ERROR_FORMAT=json`); progress bars, statistics and
/// info-level lines are not warnings and are skipped.
fn warnings_from(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|line| {
            // A progress bar redraws with carriage returns on the same line.
            let line = line.rsplit('\r').next().unwrap_or(line).trim();
            let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
                return None;
            };
            let level = obj.get("level")?.as_str()?;
            matches!(level, "WARN" | "ERROR")
                .then(|| obj.get("message")?.as_str().map(str::to_string))?
        })
        .collect()
}

async fn execute_command(
    cmd_args: Vec<String>,
    label: &str,
    secret_env: Vec<(&str, String)>,
) -> Result<Output, String> {
    let rendered = cmd_args
        .iter()
        .map(|arg| shell_escape_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    info!("▶ pcli2 {}", rendered);
    let mut command = tokio::process::Command::new(pcli2_executable());
    command
        .kill_on_drop(true)
        .args(&cmd_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in PCLI2_CHILD_ENV {
        command.env(key, value);
    }
    for (key, value) in &secret_env {
        command.env(key, value.as_str());
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Failed to execute pcli2: {}", e))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture pcli2 stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture pcli2 stderr".to_string())?;

    // Keep pipe reads scoped to the request. A limit error must stop
    // the process immediately, even if it has not exited yet.
    let output = tokio::time::timeout(PCLI2_TIMEOUT, async {
        tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(|err| format!("Failed waiting for pcli2: {err}"))
            },
            read_limited(stdout, MAX_PCLI2_OUTPUT_BYTES, "stdout"),
            read_limited(stderr, MAX_PCLI2_OUTPUT_BYTES, "stderr"),
        )
    })
    .await;

    let (status, stdout, stderr) = match output {
        Ok(Ok(output)) => output,
        Ok(Err(message)) => {
            let _ = child.kill().await;
            return Err(message);
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(format!(
                "{} failed: timed out after {:?}",
                label, PCLI2_TIMEOUT
            ));
        }
    };

    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);

    if status.success() {
        let warnings = warnings_from(&stderr);
        for warning in &warnings {
            warn!("{label}: {warning}");
        }
        Ok(Output {
            stdout: stdout.trim_end().to_string(),
            warnings,
        })
    } else {
        let code = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        let mut message = format!("{} failed (exit {})", label, code);
        let details = format_stderr(&stderr);
        if !details.is_empty() {
            message.push_str(":\n");
            message.push_str(&details);
        }
        let stdout = stdout.trim_end();
        if !stdout.is_empty() {
            message.push_str("\n--- stdout ---\n");
            message.push_str(stdout);
        }
        Err(message)
    }
}

pub fn pcli2_executable() -> String {
    env::var(PCLI2_BIN_ENV).unwrap_or_else(|_| "pcli2".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_warnings_from_keeps_only_warnings() {
        let stderr = concat!(
            "[1/2] matching\r{\"level\":\"WARN\",\"message\":\"limit reached\"}\n",
            "{\"level\":\"INFO\",\"message\":\"loaded\"}\n",
            "[2/2] done\n",
            "{\"level\":\"ERROR\",\"message\":\"one asset failed\"}\n",
        );
        assert_eq!(
            warnings_from(stderr),
            vec!["limit reached", "one asset failed"]
        );
    }

    #[test]
    fn test_tool_result_with_warnings() {
        let output = |warnings: Vec<String>| Output {
            stdout: "[1]".to_string(),
            warnings,
        };
        let clean = tool_result(output(vec![])).unwrap();
        assert_eq!(clean["structuredContent"], json!([1]));
        assert_eq!(clean["content"].as_array().unwrap().len(), 1);

        let many = (0..25).map(|i| format!("w{i}")).collect();
        let warned = tool_result(output(many)).unwrap();
        assert!(warned.get("structuredContent").is_none());
        assert_eq!(warned["content"][0]["text"], "[1]");
        let text = warned["content"][1]["text"].as_str().unwrap();
        assert!(text.contains("- w19\n- ... and 5 more warnings"), "{text}");
    }

    #[test]
    fn test_shell_escape_arg() {
        assert_eq!(shell_escape_arg("simple"), "simple");
        assert_eq!(shell_escape_arg(""), "''");
        assert_eq!(shell_escape_arg("with space"), "'with space'");
        assert_eq!(shell_escape_arg("with'quote"), "'with'\"'\"'quote'");
    }

    #[test]
    fn test_forward_secrets_moves_client_secret_to_env() {
        let argv = v(&[
            "auth",
            "login",
            "--client-id",
            "id-123",
            "--client-secret",
            "top-secret",
        ]);
        let (out, env) = forward_secrets(&argv);
        // The secret value is gone from argv; only the flagless args survive.
        assert_eq!(out, v(&["auth", "login", "--client-id", "id-123"]));
        assert_eq!(env, vec![("PCLI2_CLIENT_SECRET", "top-secret".to_string())]);
        // A repeated flag forwards every value.
        let argv = v(&["--client-secret", "a", "--client-secret", "b"]);
        let (out, env) = forward_secrets(&argv);
        assert!(out.is_empty());
        assert_eq!(
            env,
            vec![
                ("PCLI2_CLIENT_SECRET", "a".to_string()),
                ("PCLI2_CLIENT_SECRET", "b".to_string()),
            ]
        );
        // A non-secret flag with a value is left on the command line.
        let argv = v(&["--tenant", "t", "--client-id", "id"]);
        let (out, env) = forward_secrets(&argv);
        assert_eq!(out, v(&["--tenant", "t", "--client-id", "id"]));
        assert!(env.is_empty());
        // A trailing secret flag with no value is left untouched and not forwarded.
        let argv = v(&["--client-secret"]);
        let (out, env) = forward_secrets(&argv);
        assert_eq!(out, v(&["--client-secret"]));
        assert!(env.is_empty());
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_format_stderr_json_lines() {
        let stderr = r#"{"code":67,"kind":"not_found","level":"ERROR","message":"API error: Folder not found: /x"}
plain text line
{"level":"WARN","message":"something"}"#;
        let formatted = format_stderr(stderr);
        assert_eq!(
            formatted,
            "ERROR (not_found): API error: Folder not found: /x\nplain text line\nWARN: something"
        );
    }

    #[test]
    fn test_format_stderr_plain() {
        assert_eq!(format_stderr("❌ Error: boom\n"), "❌ Error: boom");
        assert_eq!(format_stderr(""), "");
    }

    #[test]
    fn test_normalize_tenant_use_alias() {
        let spec = find_tool("pcli2_tenant_use").unwrap();
        let args = normalize_args(spec, json!({"tenant_name": "demo"}));
        assert_eq!(args["name"], "demo");
        let args = normalize_args(spec, json!({"name": "a", "tenant_name": "b"}));
        assert_eq!(args["name"], "a");
    }

    #[test]
    fn test_tool_list_contains_every_spec_once() {
        let tools = tool_list();
        assert_eq!(tools.len(), TOOLS.len());
        let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TOOLS.len(), "duplicate tool names");
    }

    #[test]
    fn test_special_tools_have_specs() {
        for name in [
            TOOL_LEGACY_LIST,
            TOOL_ASSET_THUMBNAIL,
            TOOL_THUMBNAIL_CACHE_CLEANUP,
        ] {
            assert!(find_tool(name).is_some(), "{} missing from TOOLS", name);
        }
    }

    #[tokio::test]
    async fn test_call_tool_unknown() {
        let err = call_tool(json!({"name": "nope"}), None).await.unwrap_err();
        assert!(err.contains("Unknown tool"));
    }

    #[tokio::test]
    async fn test_call_tool_missing_name() {
        let err = call_tool(json!({}), None).await.unwrap_err();
        assert!(err.contains("Missing tool name"));
    }

    #[tokio::test]
    async fn test_call_tool_argument_error_does_not_spawn() {
        // Missing required argument is rejected before pcli2 would run.
        let err = call_tool(json!({"name": "pcli2_asset_get", "arguments": {}}), None)
            .await
            .unwrap_err();
        assert!(err.contains("provide one of 'uuid' or 'path'"), "{}", err);
    }

    #[tokio::test]
    async fn test_legacy_list_invalid_resource() {
        let err = call_tool(
            json!({"name": "pcli2", "arguments": {"resource": "tenant"}}),
            None,
        )
        .await
        .unwrap_err();
        assert!(err.contains("resource"));
    }

    #[tokio::test]
    async fn test_thumbnail_cache_cleanup_without_cache() {
        let result = call_tool(json!({"name": TOOL_THUMBNAIL_CACHE_CLEANUP}), None)
            .await
            .unwrap();
        assert_eq!(
            result["content"][0]["text"],
            "Thumbnail cache is not available"
        );
    }
}
