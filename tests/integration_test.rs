use axum::body::Bytes;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderValue};
use axum::{body::to_bytes, extract::State, http::StatusCode, response::IntoResponse};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use pcli2_mcp::{
    AppState,
    mcp::{
        HDR_METHOD, HDR_NAME, HDR_PROTOCOL_VERSION, META_PROTOCOL_VERSION, PROTOCOL_VERSION,
        authed_mcp, handle_mcp,
    },
    pcli::{PCLI2_BIN_ENV, call_tool, run_pcli2_command, run_pcli2_tenant_list, run_pcli2_version},
    thumbnail::{ThumbnailCache, ThumbnailCacheConfig},
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::OnceLock};
use tokio::sync::Mutex;

struct EnvVarGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let original = std::env::var(key).ok();
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, original }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn test_env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Valid 2026-07-28 request-metadata headers for a method. `name` is the tool
/// name for `tools/call` (mirrored into the `Mcp-Name` header); other methods
/// pass `None`.
fn protocol_headers(method: &str, name: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HDR_PROTOCOL_VERSION,
        HeaderValue::from_static(PROTOCOL_VERSION),
    );
    headers.insert(HDR_METHOD, HeaderValue::from_str(method).unwrap());
    if let Some(name) = name {
        headers.insert(HDR_NAME, HeaderValue::from_str(name).unwrap());
    }
    headers
}

/// The `_meta` block every request body must carry, mirroring the protocol
/// version header.
fn request_meta() -> Value {
    json!({ META_PROTOCOL_VERSION: PROTOCOL_VERSION })
}

fn make_mock_pcli2() -> PathBuf {
    static MOCK: OnceLock<PathBuf> = OnceLock::new();
    MOCK.get_or_init(|| {
        let path = std::env::current_exe().unwrap().with_file_name(format!(
            "mock-pcli2-{}{}",
            std::process::id(),
            std::env::consts::EXE_SUFFIX
        ));
        let status = std::process::Command::new("rustc")
            .args(["--edition=2024", "tests/fixtures/mock.rs", "-o"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    })
    .clone()
}

#[tokio::test]
async fn mock_pcli2_version_and_tenant_list() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let version = run_pcli2_version().await.expect("version");
    assert_eq!(version.trim(), "pcli2 9.9.9");

    let args = json!({
        "format": "json",
        "pretty": false,
        "headers": false
    });
    let list = run_pcli2_tenant_list(args).await.expect("tenant list");
    assert_eq!(
        list,
        "tenant\nlist\n--format\njson\nENV NO_INPUT=1 NO_COLOR=1 NO_UPDATE_CHECK=1 ERROR_FORMAT=json FORMAT=json SAFE_CSV=1"
    );
}

#[tokio::test]
async fn mock_pcli2_error_includes_label() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let err = run_pcli2_command(vec!["oops".to_string()], "pcli2 oops")
        .await
        .expect_err("expected error");
    assert!(err.starts_with("pcli2 oops failed (exit 67)"), "{}", err);
    assert!(err.contains("ERROR (not_found): mock failure"), "{}", err);
    assert!(err.contains("partial stdout"), "{}", err);
}

#[tokio::test]
async fn jsonrpc_parse_error_returns_32700() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let response = handle_mcp(State(state), HeaderMap::new(), Bytes::from("{bad json"))
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(value["error"]["code"], -32700);
}

#[tokio::test]
async fn jsonrpc_invalid_request_returns_32600() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let response = handle_mcp(
        State(state),
        HeaderMap::new(),
        Bytes::from(r#"{"jsonrpc":"2.0","id":1}"#),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(value["error"]["code"], -32600);
}

#[tokio::test]
async fn jsonrpc_notification_returns_no_content() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let response = handle_mcp(
        State(state),
        HeaderMap::new(),
        Bytes::from(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(to_bytes(response.into_body(), 1).await.unwrap().is_empty());
}

#[tokio::test]
async fn logging_on_tools_call_outputs_command() {
    let _lock = test_env_lock().lock().await;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("debug"))
        .with_writer(std::io::stdout)
        .try_init();

    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let state = AppState {
        server_name: "mock".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };

    let request = tools_call("pcli2_tenant_list", json!({}));
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_tenant_list")),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_initialize_method() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };

    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    });
    let response = handle_mcp(
        State(state),
        HeaderMap::new(),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    // Modern-only: the legacy initialize handshake is refused with the
    // protocol's UnsupportedProtocolVersionError, naming the supported version.
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&body).expect("json");

    assert_eq!(value["error"]["code"], -32022);
    assert_eq!(
        value["error"]["data"]["supported"],
        json!([PROTOCOL_VERSION])
    );
}

#[tokio::test]
async fn test_tools_list_method() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };

    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/list", None),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&body).expect("json");

    assert_eq!(value["result"]["resultType"], "complete");
    assert!(value["result"]["tools"].is_array());
    assert!(!value["result"]["tools"].as_array().unwrap().is_empty());
    assert!(value["result"]["ttlMs"].is_number());
    assert_eq!(value["result"]["cacheScope"], "public");
}

#[tokio::test]
async fn test_unknown_method_returns_error() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };

    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "unknown/method",
        "params": { "_meta": request_meta() }
    });
    let response = handle_mcp(
        State(state),
        protocol_headers("unknown/method", None),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    // Unknown methods are a 404 with a JSON-RPC MethodNotFound error.
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&body).expect("json");

    assert_eq!(value["error"]["code"], -32601);
}

#[tokio::test]
async fn test_jsonrpc_wrong_version() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };

    let request = json!({
        "jsonrpc": "1.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    });
    let response = handle_mcp(
        State(state),
        HeaderMap::new(),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&body).expect("json");

    assert_eq!(value["error"]["code"], -32600);
}

// ---------------------------------------------------------------------------
// 2026-07-28 protocol: server/discover, request-header validation, and
// version negotiation.
// ---------------------------------------------------------------------------

fn plain_state() -> AppState {
    AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    }
}

#[tokio::test]
async fn server_discover_returns_capabilities() {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server/discover",
        "params": { "_meta": request_meta() }
    });
    let response = handle_mcp(
        State(plain_state()),
        protocol_headers("server/discover", None),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;

    let result = &value["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!([PROTOCOL_VERSION]));
    assert!(result["capabilities"]["tools"].is_object());
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "test"
    );
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["version"],
        "0.0.0"
    );
    assert!(result["ttlMs"].is_number());
    assert_eq!(result["cacheScope"], "public");
}

#[tokio::test]
async fn missing_protocol_version_header_is_rejected() {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    // Only Mcp-Method is present; the required MCP-Protocol-Version is missing.
    let mut headers = HeaderMap::new();
    headers.insert("mcp-method", HeaderValue::from_static("tools/list"));
    let response = handle_mcp(
        State(plain_state()),
        headers,
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32020);
}

#[tokio::test]
async fn unsupported_protocol_version_is_rejected() {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "1999-01-01" } }
    });
    let mut headers = protocol_headers("tools/list", None);
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static("1999-01-01"),
    );
    let response = handle_mcp(
        State(plain_state()),
        headers,
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32022);
    assert_eq!(
        value["error"]["data"]["supported"],
        json!([PROTOCOL_VERSION])
    );
    assert_eq!(value["error"]["data"]["requested"], "1999-01-01");
}

#[tokio::test]
async fn header_body_version_mismatch_is_rejected() {
    // The header is a supported version, but the body's _meta disagrees.
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "2025-03-26" } }
    });
    let response = handle_mcp(
        State(plain_state()),
        protocol_headers("tools/list", None),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32020);
}

#[tokio::test]
async fn missing_method_header_is_rejected() {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    // Only the protocol-version header is present; Mcp-Method is missing.
    let mut headers = HeaderMap::new();
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(PROTOCOL_VERSION),
    );
    let response = handle_mcp(
        State(plain_state()),
        headers,
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32020);
}

#[tokio::test]
async fn method_header_mismatch_is_rejected() {
    // Mcp-Method says tools/list but the body method is server/discover.
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server/discover",
        "params": { "_meta": request_meta() }
    });
    let response = handle_mcp(
        State(plain_state()),
        protocol_headers("tools/list", None),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32020);
}

#[tokio::test]
async fn tools_call_requires_name_header() {
    let request = tools_call("pcli2_tenant_list", json!({}));
    // Mcp-Method is present but the required Mcp-Name is missing.
    let mut headers = HeaderMap::new();
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(PROTOCOL_VERSION),
    );
    headers.insert("mcp-method", HeaderValue::from_static("tools/call"));
    let response = handle_mcp(
        State(plain_state()),
        headers,
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32020);
}

#[tokio::test]
async fn name_header_mismatch_is_rejected() {
    // Mcp-Name names a different tool than the body.
    let request = tools_call("pcli2_tenant_list", json!({}));
    let response = handle_mcp(
        State(plain_state()),
        protocol_headers("tools/call", Some("pcli2_asset_get")),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert_eq!(value["error"]["code"], -32020);
}

#[tokio::test]
async fn name_header_accepts_base64_sentinel() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let request = tools_call("pcli2_tenant_list", json!({}));
    let encoded = BASE64_STANDARD.encode("pcli2_tenant_list");
    let mut headers = protocol_headers("tools/call", None);
    headers.insert(
        "mcp-name",
        HeaderValue::from_str(&format!("=?base64?{}?=", encoded)).unwrap(),
    );
    let response = handle_mcp(
        State(plain_state()),
        headers,
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    // The sentinel decodes to the body tool name, so validation passes and the
    // call is dispatched (a 200 result, not a 400 header mismatch).
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert!(value["result"]["isError"].is_null());
}

async fn call_text(name: &str, arguments: Value) -> Result<String, String> {
    let result = call_tool(json!({"name": name, "arguments": arguments}), None).await?;
    Ok(result["content"][0]["text"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn call_tool_builds_expected_argv() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let text = call_text(
        "pcli2_asset_geometric_match",
        json!({"path": "/A/part with space.stl", "threshold": 85, "format": "csv", "headers": true}),
    )
    .await
    .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        &lines[..lines.len() - 1],
        &[
            "asset",
            "geometric-match",
            "--path",
            "/A/part with space.stl",
            "--threshold",
            "85",
            "--headers",
            "--format",
            "csv"
        ]
    );

    // Legacy combined tool delegates to asset list, now accepting folder_uuid.
    let text = call_text("pcli2", json!({"resource": "asset", "folder_uuid": "fu"}))
        .await
        .unwrap();
    assert!(
        text.starts_with("asset\nlist\n--folder-uuid\nfu\n"),
        "{}",
        text
    );
    let text = call_text("pcli2", json!({"format": "tree"})).await.unwrap();
    assert!(
        text.starts_with("folder\nlist\n--format\ntree\n"),
        "{}",
        text
    );

    // Backward-compatible tenant_name alias.
    let text = call_text("pcli2_tenant_use", json!({"tenant_name": "demo"}))
        .await
        .unwrap();
    assert!(text.starts_with("tenant\nuse\n--name\ndemo\n"), "{}", text);

    // Positional argument.
    let text = call_text("pcli2_user_get", json!({"user_id": "u-1"}))
        .await
        .unwrap();
    assert!(text.starts_with("user\nget\nu-1\n"), "{}", text);
}

#[tokio::test]
async fn call_tool_reports_pcli2_failure() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    // The mock fails for the bare "oops" argv; route it through the version tool's
    // command by faking a spec is not possible, so use run_pcli2_command directly
    // and a tool with an argument error for the pre-spawn path.
    let err = call_text(
        "pcli2_folder_geometric_match",
        json!({"folder_path": "/a", "threshold": 200}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("between 0 and 100"), "{}", err);
}

#[tokio::test]
async fn successful_call_reports_pcli2_warnings() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());
    let _warn = EnvVarGuard::set("PCLI2_TEST_WARN", "1");

    let result = call_tool(
        json!({"name": "pcli2_folder_visual_match", "arguments": {"folder_path": "/a"}}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(result["content"][0]["text"], "[]");
    let warning = result["content"][1]["text"].as_str().unwrap();
    assert!(
        warning.contains("further matches were not fetched"),
        "{warning}"
    );
    assert!(result.get("structuredContent").is_none());
}

#[tokio::test]
async fn asset_thumbnail_returns_native_image_content() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let result = call_tool(
        json!({"name": "pcli2_asset_thumbnail", "arguments": {"uuid": "abc"}}),
        None,
    )
    .await
    .unwrap();
    // Native MCP image content: a base64 PNG block, not an HTML wrapper.
    assert_eq!(result["content"][0]["type"], "image");
    assert_eq!(result["content"][0]["mimeType"], "image/png");
    let data = result["content"][0]["data"].as_str().unwrap();
    // The first six bytes of the PNG signature always encode to this prefix.
    assert!(data.starts_with("iVBORw0K"), "not a base64 PNG: {}", data);
}

#[tokio::test]
async fn asset_thumbnail_caches_thumbnail_for_http_endpoint() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let mut cache_dir = std::env::temp_dir();
    cache_dir.push(format!("pcli2-mcp-thumb-it-{}", std::process::id()));
    let cache = ThumbnailCache::new(ThumbnailCacheConfig::new(
        cache_dir,
        std::time::Duration::from_secs(60),
        "localhost",
        8080,
    ))
    .unwrap();

    let result = call_tool(
        json!({"name": "pcli2_asset_thumbnail", "arguments": {"uuid": "abc"}}),
        Some(&cache),
    )
    .await
    .unwrap();
    // The MCP response is native image content ...
    assert_eq!(result["content"][0]["type"], "image");
    // ... and the thumbnail is also cached on disk for /thumbnail/:cache_key.
    // The cache key is timestamp-based, so verify the cache directory gained
    // entries (the PNG plus its metadata) rather than predicting the key.
    let entries: Vec<_> = std::fs::read_dir(cache.cache_dir()).unwrap().collect();
    assert!(!entries.is_empty(), "thumbnail was not cached");
}

#[tokio::test]
async fn tools_list_advertises_new_pcli2_v2_tools() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/list", None),
        Bytes::from(request.to_string()),
    )
    .await
    .into_response();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = value["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in [
        "pcli2",
        "pcli2_doctor",
        "pcli2_tenant_metadata_list",
        "pcli2_tenant_metadata_assets",
        "pcli2_tenant_metadata_coverage",
        "pcli2_tenant_metadata_missing",
        "pcli2_tenant_metadata_rename",
        "pcli2_tenant_metadata_delete",
        "pcli2_tenant_failures",
        "pcli2_tenant_usage",
        "pcli2_folder_list",
        "pcli2_folder_create",
        "pcli2_folder_delete",
        "pcli2_folder_description_get",
        "pcli2_folder_description_set",
        "pcli2_folder_description_clear",
        "pcli2_folder_upload",
        "pcli2_asset_list",
        "pcli2_asset_create",
        "pcli2_asset_delete",
        "pcli2_asset_similarity",
        "pcli2_asset_dependency_diff",
        "pcli2_asset_resolve_dependency",
        "pcli2_asset_move",
        "pcli2_asset_diagnose",
        "pcli2_asset_counts",
        "pcli2_asset_inventory",
        "pcli2_asset_metadata_get",
        "pcli2_asset_metadata_create_batch",
        "pcli2_asset_metadata_inference",
        "pcli2_auth_expiration",
        "pcli2_config_validate",
        "pcli2_report_list",
        "pcli2_report_create",
        "pcli2_report_download",
        "pcli2_catalog_list",
        "pcli2_catalog_geometric_match",
        "pcli2_api",
        "pcli2_cache_clear",
        "pcli2_thumbnail_cache_cleanup",
    ] {
        assert!(names.contains(&expected), "missing tool {}", expected);
    }
    for tool in value["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert!(tool["inputSchema"]["properties"].is_object());
        assert!(tool["inputSchema"]["required"].is_array());
        // 2026-07-28: every tool carries a title and annotations.
        assert!(
            tool["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty())
        );
        assert!(tool["annotations"]["readOnlyHint"].is_boolean());
        assert!(tool["annotations"]["destructiveHint"].is_boolean());
        assert!(tool["annotations"]["idempotentHint"].is_boolean());
        assert!(tool["annotations"]["openWorldHint"].is_boolean());
    }
}

// ---------------------------------------------------------------------------
// Error contract (H1): execution/validation failures surface as `isError`
// content so the model can self-correct; only malformed JSON-RPC raises a
// JSON-RPC error.
// ---------------------------------------------------------------------------

async fn response_json(response: axum::response::Response) -> Value {
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    serde_json::from_slice(&body).expect("json")
}

fn tools_call(name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
            "_meta": request_meta()
        }
    })
}

fn bearer_headers(token: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(token) = token {
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
    }
    headers
}

#[tokio::test]
async fn successful_call_omits_is_error() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_tenant_list")),
        Bytes::from(serde_json::to_string(&tools_call("pcli2_tenant_list", json!({}))).unwrap()),
    )
    .await
    .into_response();
    let value = response_json(response).await;
    // A success carries `result` without a top-level `error`, and no `isError`.
    assert!(value.get("error").is_none() || value["error"].is_null());
    assert!(value["result"].is_object());
    assert!(value["result"]["isError"].is_null());
}

#[tokio::test]
async fn execution_failure_reports_is_error() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());
    // Force pcli2 to exit non-zero for any command.
    let _fail = EnvVarGuard::set("PCLI2_TEST_FAIL", "1");

    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_tenant_list")),
        Bytes::from(serde_json::to_string(&tools_call("pcli2_tenant_list", json!({}))).unwrap()),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    // The failed pcli2 run is a tool result with `isError: true`, not a JSON-RPC
    // error, so the model reads the message and can retry.
    assert!(value.get("error").is_none() || value["error"].is_null());
    assert_eq!(value["result"]["isError"], json!(true));
    assert!(
        value["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("forced test failure"),
        "error message not forwarded: {}",
        value["result"]["content"][0]["text"]
    );
}

#[tokio::test]
async fn validation_error_reports_is_error() {
    let state = AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: false,
        ..Default::default()
    };
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_asset_get")),
        Bytes::from(serde_json::to_string(&tools_call("pcli2_asset_get", json!({}))).unwrap()),
    )
    .await
    .into_response();
    let value = response_json(response).await;
    assert_eq!(value["result"]["isError"], json!(true));
    assert!(
        value["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("provide one of 'uuid' or 'path'")
    );
}

// ---------------------------------------------------------------------------
// Read-only mode (H2a)
// ---------------------------------------------------------------------------

fn read_only_state() -> AppState {
    AppState {
        server_name: "test".to_string(),
        server_version: "0.0.0".to_string(),
        thumbnail_cache: std::sync::Arc::new(None),
        token: None,
        read_only: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn read_only_refuses_mutation() {
    let state = read_only_state();
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_asset_delete")),
        Bytes::from(
            serde_json::to_string(&tools_call(
                "pcli2_asset_delete",
                json!({"uuid": "u", "yes": true}),
            ))
            .unwrap(),
        ),
    )
    .await
    .into_response();
    let value = response_json(response).await;
    assert_eq!(value["result"]["isError"], json!(true));
    assert!(
        value["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("read-only"),
        "refusal message: {}",
        value["result"]["content"][0]["text"]
    );
}

#[tokio::test]
async fn read_only_refuses_api_write() {
    let state = read_only_state();
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_api")),
        Bytes::from(
            serde_json::to_string(&tools_call(
                "pcli2_api",
                json!({"path": "/x", "method": "POST", "field": ["a=1"]}),
            ))
            .unwrap(),
        ),
    )
    .await
    .into_response();
    let value = response_json(response).await;
    assert_eq!(value["result"]["isError"], json!(true));
    assert!(
        value["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("GET/HEAD"),
        "refusal message: {}",
        value["result"]["content"][0]["text"]
    );
}

#[tokio::test]
async fn read_only_allows_api_read() {
    let _lock = test_env_lock().lock().await;
    let script_path = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script_path.to_string_lossy().as_ref());

    let state = read_only_state();
    let response = handle_mcp(
        State(state),
        protocol_headers("tools/call", Some("pcli2_api")),
        Bytes::from(
            serde_json::to_string(&tools_call(
                "pcli2_api",
                json!({"path": "/tenants/me", "method": "GET"}),
            ))
            .unwrap(),
        ),
    )
    .await
    .into_response();
    let value = response_json(response).await;
    // A GET with no body is permitted: not refused, so `isError` is absent.
    assert!(value["result"]["isError"].is_null());
    assert!(
        value["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("api")
    );
}

// ---------------------------------------------------------------------------
// Bearer-token authentication (H2a)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn open_route_requires_no_token() {
    let state = AppState {
        token: None,
        ..read_only_state()
    };
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    let response = authed_mcp(
        State(state),
        protocol_headers("tools/list", None),
        Bytes::from(serde_json::to_string(&request).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn missing_token_is_rejected() {
    let state = AppState {
        token: Some("s3cr3t".to_string()),
        ..read_only_state()
    };
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
    let response = authed_mcp(
        State(state),
        bearer_headers(None),
        Bytes::from(serde_json::to_string(&request).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invalid_token_is_rejected() {
    let state = AppState {
        token: Some("s3cr3t".to_string()),
        ..read_only_state()
    };
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
    let response = authed_mcp(
        State(state),
        bearer_headers(Some("wrong")),
        Bytes::from(serde_json::to_string(&request).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn valid_token_is_allowed() {
    let state = AppState {
        token: Some("s3cr3t".to_string()),
        ..read_only_state()
    };
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    let mut headers = protocol_headers("tools/list", None);
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str("Bearer s3cr3t").unwrap(),
    );
    let response = authed_mcp(
        State(state),
        headers,
        Bytes::from(serde_json::to_string(&request).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert!(value["result"]["tools"].is_array());
}

#[tokio::test]
async fn ping_is_no_longer_supported() {
    // The 2026-07-28 revision drops `ping`; liveness is /health and /ready.
    for id in [json!(0), json!("probe")] {
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "ping",
            "params": { "_meta": request_meta() }
        });
        let response = authed_mcp(
            State(read_only_state()),
            protocol_headers("ping", None),
            Bytes::from(request.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], -32601);
    }
}

#[tokio::test]
async fn browser_origin_must_match_loopback_authority() {
    for (origin, expected) in [
        ("http://localhost:8080", StatusCode::OK),
        ("http://localhost:8081", StatusCode::FORBIDDEN),
        ("https://example.org", StatusCode::FORBIDDEN),
        ("null", StatusCode::FORBIDDEN),
    ] {
        let mut headers = protocol_headers("tools/list", None);
        headers.insert("host", HeaderValue::from_static("localhost:8080"));
        headers.insert("origin", HeaderValue::from_static(origin));
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": { "_meta": request_meta() }
        });
        let response = authed_mcp(
            State(read_only_state()),
            headers,
            Bytes::from(request.to_string()),
        )
        .await;
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn read_only_discovery_hides_writes() {
    let list_request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": request_meta() }
    });
    let response = authed_mcp(
        State(read_only_state()),
        protocol_headers("tools/list", None),
        Bytes::from(list_request.to_string()),
    )
    .await;
    let result = response_json(response).await;
    let tools = result["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "pcli2_asset_list"));
    for name in [
        "pcli2_asset_delete",
        "pcli2_auth_login",
        "pcli2_asset_metadata_inference",
        "pcli2_tenant_metadata_rename",
        "pcli2_tenant_metadata_delete",
    ] {
        assert!(!tools.iter().any(|t| t["name"] == name));
        let request = tools_call(name, json!({}));
        let response = authed_mcp(
            State(read_only_state()),
            protocol_headers("tools/call", Some(name)),
            Bytes::from(request.to_string()),
        )
        .await;
        let body = response_json(response).await;
        assert_eq!(body["result"]["isError"], true);
        assert!(
            body["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("read-only")
        );
    }
}

#[tokio::test]
async fn login_keeps_secret_out_of_argv_with_flag_like_client_id() {
    let _lock = test_env_lock().lock().await;
    let script = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script.to_str().unwrap());
    let result = call_tool(json!({"name":"pcli2_auth_login","arguments":{"client_id":"--client-secret","client_secret":"test-only-secret"}}),None).await.unwrap();
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("--client-id\n--client-secret"));
    assert!(!text.contains("test-only-secret"));
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_command_stops_child() {
    use tokio::time::{Duration, sleep, timeout};
    let _lock = test_env_lock().lock().await;
    let script = make_mock_pcli2();
    let _guard = EnvVarGuard::set(PCLI2_BIN_ENV, script.to_str().unwrap());
    let path = script.with_extension("pid");
    let task = tokio::spawn(run_pcli2_command(
        vec!["sleep-test".into(), path.display().to_string()],
        "sleep-test",
    ));
    let pid = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(s) = std::fs::read_to_string(&path)
                && let Ok(pid) = s.trim().parse::<u32>()
            {
                break pid.to_string();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(3), async {
        while std::process::Command::new("kill")
            .args(["-0", &pid])
            .output()
            .unwrap()
            .status
            .success()
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("child survived cancellation");
}
