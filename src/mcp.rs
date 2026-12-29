use crate::{
    AppState,
    cli::{ARG_CLIENT, ARG_HOST, ARG_PORT, CLIENT_CLAUDE, CLIENT_QWEN_AGENT, CLIENT_QWEN_CODE},
    pcli::*,
    tools::{api_request_is_read_only, is_mutation},
};
use anyhow::{Result, anyhow};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use clap::ArgMatches;
use http::header::AUTHORIZATION;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use tracing::{info, warn};

pub const MCP_SERVER_ALIAS: &str = "pcli2";
pub const MCP_REMOTE_COMMAND: &str = "npx";
pub const MCP_REMOTE_PACKAGE: &str = "mcp-remote";

// ---------------------------------------------------------------------------
// Model Context Protocol, revision 2026-07-28 (stateless)
// ---------------------------------------------------------------------------
//
// This server speaks the stateless 2026-07-28 revision only: there is no
// `initialize` handshake and no protocol-level session. Every request carries
// its protocol version and client metadata in `params._meta`, mirrored into
// request headers so intermediaries can route without parsing the body. See
// <https://modelcontextprotocol.io/specification/2026-07-28>.

/// The single protocol revision this server implements.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

/// The protocol versions this server supports. Modern-only: the stateless
/// 2026-07-28 revision, with no `initialize` handshake or sessions.
pub const SUPPORTED_VERSIONS: &[&str] = &[PROTOCOL_VERSION];

/// Request-metadata headers (mirrored from the JSON-RPC body). All are
/// REQUIRED on every `POST /mcp` request; `Mcp-Name` additionally on
/// `tools/call`.
pub const HDR_PROTOCOL_VERSION: &str = "mcp-protocol-version";
pub const HDR_METHOD: &str = "mcp-method";
pub const HDR_NAME: &str = "mcp-name";

/// `_meta` keys a client sends on every request.
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// `_meta` key this server reports its identity under in `server/discover`.
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC error codes. `-32020`/`-32022` are the protocol-reserved codes
/// for header validation and version negotiation.
pub const CODE_PARSE_ERROR: i64 = -32700;
pub const CODE_INVALID_REQUEST: i64 = -32600;
pub const CODE_METHOD_NOT_FOUND: i64 = -32601;
pub const CODE_HEADER_MISMATCH: i64 = -32020;
pub const CODE_UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// Caching hints for the cacheable results (`server/discover`, `tools/list`).
/// The tool table is compiled in and never changes between requests, so a long
/// freshness window is honest; `"public"` because the list carries no
/// per-caller data (read-only filtering is a server-wide setting, not per-user).
pub const CACHE_TTL_MS: u64 = 3_600_000;
pub const CACHE_SCOPE: &str = "public";

#[derive(Debug, Deserialize)]
pub struct RpcRequest {
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: Option<String>,
    params: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct RpcResponse {
    jsonrpc: &'static str,
    id: Value,
    result: Value,
}

#[derive(Debug, Serialize)]
pub struct RpcErrorResponse {
    jsonrpc: &'static str,
    id: Value,
    error: RpcErrorBody,
}

#[derive(Debug, Serialize)]
pub struct RpcErrorBody {
    code: i64,
    message: String,
    /// Structured detail (e.g. `{"supported": [...], "requested": "..."}` for
    /// `UnsupportedProtocolVersionError`). Omitted when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl RpcErrorBody {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn with_data(code: i64, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }
}

pub fn run_config(matches: &ArgMatches) -> Result<()> {
    let client = matches
        .get_one::<String>(ARG_CLIENT)
        .map(String::as_str)
        .unwrap_or(CLIENT_CLAUDE);
    let host = matches
        .get_one::<String>(ARG_HOST)
        .map(String::as_str)
        .unwrap_or("localhost");
    let port = *matches.get_one::<u16>(ARG_PORT).unwrap_or(&8080);

    let config = build_client_config(client, host, port)?;
    let output = serde_json::to_string_pretty(&config)?;
    println!("{}", output);
    Ok(())
}

fn build_client_config(client: &str, host: &str, port: u16) -> Result<Value> {
    let server_entry = json!({
        MCP_SERVER_ALIAS: {
            "command": MCP_REMOTE_COMMAND,
            "args": [
                "-y",
                MCP_REMOTE_PACKAGE,
                format!("http://{}:{}/mcp", host, port)
            ]
        }
    });

    let config = match client {
        CLIENT_CLAUDE | CLIENT_QWEN_CODE | CLIENT_QWEN_AGENT => {
            json!({ "mcpServers": server_entry })
        }
        _ => return Err(anyhow!("Unsupported client '{}'", client)),
    };

    Ok(config)
}

fn parse_rpc_request(value: Value) -> Result<RpcRequest, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "Invalid Request: expected a JSON object".to_string())?;
    let jsonrpc = match obj.get("jsonrpc") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err("Invalid Request: 'jsonrpc' must be a string".to_string());
        }
        None => None,
    };
    let id = obj.get("id").cloned();
    let method = match obj.get("method") {
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return Err("Invalid Request: 'method' must be a string".to_string()),
        None => None,
    };
    let params = obj.get("params").cloned();
    Ok(RpcRequest {
        jsonrpc,
        id,
        method,
        params,
    })
}

/// Constant-time string comparison to keep a token check timing-insensitive.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Authenticating front door for the `/mcp` route.
///
/// When the server is configured with a token (`--token` or `MCP_TOKEN`), every
/// request must carry `Authorization: Bearer <token>`, compared in constant time.
/// With no token configured the route is open (the original behaviour), which is
/// correct for a server bound to loopback. Delegates to [`handle_mcp`] for the
/// actual JSON-RPC dispatch.
pub async fn authed_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    // Native clients usually omit Origin. Browser requests must come from
    // the same loopback authority, even when bearer auth is disabled.
    let mut origins = headers.get_all(http::header::ORIGIN).iter();
    if let Some(origin) = origins.next() {
        let allowed = headers
            .get(http::header::HOST)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.parse::<http::uri::Authority>().ok())
            .is_some_and(|host| {
                matches!(host.host(), "localhost" | "127.0.0.1" | "[::1]")
                    && origin.as_bytes() == format!("http://{host}").as_bytes()
            });
        if !allowed || origins.next().is_some() {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let token = state.token.clone();
    if let Some(expected) = token {
        let provided = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        match provided {
            Some(provided) if constant_time_eq(provided.as_bytes(), expected.as_bytes()) => {}
            Some(_) => {
                warn!("rejected /mcp request with an invalid bearer token");
                return (StatusCode::UNAUTHORIZED, "invalid bearer token").into_response();
            }
            None => return (StatusCode::UNAUTHORIZED, "missing bearer token").into_response(),
        }
    }
    handle_mcp(State(state), headers, bytes).await
}

/// Public MCP handler. Runs [`handle_mcp_inner`] and counts a JSON-RPC-level
/// error for every non-2xx response. A 2xx response is a successful request:
/// even a tool run that reports `isError` content is a successful transport, so
/// it is *not* counted as an error here.
pub async fn handle_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let response = handle_mcp_inner(State(state.clone()), headers, bytes).await;
    if !response.status().is_success() {
        state.metrics.errors_total.fetch_add(1, Ordering::Relaxed);
    }
    response
}

async fn handle_mcp_inner(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    state.metrics.requests_total.fetch_add(1, Ordering::Relaxed);
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return json_error(
                Value::Null,
                CODE_PARSE_ERROR,
                "Parse error: invalid JSON".to_string(),
            )
            .into_response();
        }
    };

    let request = match parse_rpc_request(value) {
        Ok(request) => request,
        Err(message) => {
            return json_error(Value::Null, CODE_INVALID_REQUEST, message).into_response();
        }
    };

    let id = request.id.clone().unwrap_or(Value::Null);
    if let Some(version) = request.jsonrpc.as_deref()
        && version != "2.0"
    {
        return json_error(
            id,
            CODE_INVALID_REQUEST,
            format!("Invalid jsonrpc version '{}'", version),
        )
        .into_response();
    }
    let method = match request.method.as_deref() {
        Some(method) => method,
        None => {
            return json_error(
                id,
                CODE_INVALID_REQUEST,
                "Invalid Request: missing 'method'".to_string(),
            )
            .into_response();
        }
    };

    // Legacy `initialize` handshake: this server is modern-only (stateless
    // 2026-07-28), so it has no `initialize`. Name the supported versions in the
    // error so a legacy client can tell this is a modern server instead of
    // falling back to the old transport.
    if method == "initialize" {
        info!("🧩 initialize (legacy handshake refused)");
        return json_error_with(
            id,
            StatusCode::BAD_REQUEST,
            CODE_UNSUPPORTED_PROTOCOL_VERSION,
            format!(
                "This server implements MCP protocol version {PROTOCOL_VERSION} (stateless); \
                 the initialize handshake is not supported."
            ),
            Some(json!({
                "supported": supported_versions(),
                "requested": "initialize",
            })),
        );
    }

    // A JSON-RPC notification (no `id`) is accepted with 202 and no body. The
    // 2026-07-28 revision defines no client-to-server notifications over
    // Streamable HTTP, so this only ever catches stray legacy traffic.
    if id.is_null() {
        return StatusCode::ACCEPTED.into_response();
    }

    // 2026-07-28 request-metadata validation: the mirrored headers must be
    // present and must match the request body, so a load balancer or gateway
    // cannot route on one source of truth while the server executes another.
    if let Err(err) = validate_request_headers(&headers, method, &request) {
        return json_error_with(
            Value::Null,
            StatusCode::BAD_REQUEST,
            err.code,
            err.message,
            err.data,
        );
    }

    match method {
        "server/discover" => {
            info!("🔎 server/discover");
            json_ok_status(id, discover_result(&state), StatusCode::OK)
        }
        "tools/list" => {
            info!("🔧 tools/list");
            let mut tools = tool_list();
            if state.read_only {
                tools.retain(|tool| tool["name"].as_str().is_some_and(|name| !is_mutation(name)));
            }
            let result = complete(json!({
                "tools": tools,
                "ttlMs": CACHE_TTL_MS,
                "cacheScope": CACHE_SCOPE,
            }));
            json_ok_status(id, result, StatusCode::OK)
        }
        "tools/call" => {
            let params = request.params.clone().unwrap_or_else(|| json!({}));
            let tool_name = params
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown");
            info!("🔧 tools/call name={}", tool_name);
            state
                .metrics
                .tool_calls_total
                .fetch_add(1, Ordering::Relaxed);

            // In read-only mode refuse anything that mutates remote data, an
            // auth/session, or local config state, and constrain the generic API
            // passthrough to read-only requests.
            if state.read_only {
                if is_mutation(tool_name) {
                    let message = format!(
                        "Refused: this server runs in read-only mode. Tool '{tool_name}' \
                         would change Physna data, an authentication session, or local configuration.",
                    );
                    warn!("rejected read-only violation: {message}");
                    return json_ok_status(id, complete(error_result(message)), StatusCode::OK);
                }
                let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
                if tool_name == "pcli2_api" && !api_request_is_read_only(&arguments) {
                    let message = "Refused: in read-only mode pcli2_api may only send \
                        GET/HEAD requests with no request body."
                        .to_string();
                    warn!("rejected read-only violation: {message}");
                    return json_ok_status(id, complete(error_result(message)), StatusCode::OK);
                }
            }

            match call_tool(params, state.thumbnail_cache.as_ref().as_ref()).await {
                // A successful tool run returns the model's content.
                Ok(result) => json_ok_status(id, complete(result), StatusCode::OK),
                // An execution or validation failure is reported to the model as
                // `isError` content, so it can read the pcli2 message and
                // self-correct instead of the client surfacing a hard error.
                Err(message) => json_ok_status(id, complete(error_result(message)), StatusCode::OK),
            }
        }
        _ => json_error_with(
            id,
            StatusCode::NOT_FOUND,
            CODE_METHOD_NOT_FOUND,
            format!("Method '{}' not found", method),
            None,
        ),
    }
}

/// The `server/discover` result: supported protocol versions, capabilities,
/// identity, and (when the startup check ran) instructions for the model.
fn discover_result(state: &AppState) -> Value {
    let mut meta = serde_json::Map::new();
    meta.insert(
        META_SERVER_INFO.to_string(),
        json!({ "name": state.server_name, "version": state.server_version }),
    );

    let mut result = serde_json::Map::new();
    result.insert("supportedVersions".to_string(), supported_versions());
    result.insert("capabilities".to_string(), json!({ "tools": {} }));
    result.insert("_meta".to_string(), Value::Object(meta));
    result.insert("ttlMs".to_string(), json!(CACHE_TTL_MS));
    result.insert("cacheScope".to_string(), json!(CACHE_SCOPE));

    // Surface the pcli2 startup self-check to the model via `instructions` when
    // the check ran, so the model knows which pcli2 it is driving and whether it
    // is supported. An un-run check renders empty and is omitted.
    let instructions = state.pcli2_status.instructions();
    if !instructions.is_empty() {
        result.insert("instructions".to_string(), json!(instructions));
    }

    complete(Value::Object(result))
}

/// `["2026-07-28"]` as a JSON array, for `supportedVersions` and the
/// `UnsupportedProtocolVersionError` `data`.
fn supported_versions() -> Value {
    Value::Array(
        SUPPORTED_VERSIONS
            .iter()
            .map(|version| json!(version))
            .collect(),
    )
}

/// A request-metadata validation failure. Kept small (rather than returning a
/// `Response` directly) so the validation helper stays cheap to return.
struct HeaderError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl HeaderError {
    /// A `400` / `-32020` header mismatch.
    fn mismatch(message: impl Into<String>) -> Self {
        Self {
            code: CODE_HEADER_MISMATCH,
            message: message.into(),
            data: None,
        }
    }

    /// A `400` / `-32022` unsupported protocol version, naming the versions the
    /// server supports and the one that was requested.
    fn unsupported_version(version: &str) -> Self {
        Self {
            code: CODE_UNSUPPORTED_PROTOCOL_VERSION,
            message: format!("Unsupported protocol version '{}'", version),
            data: Some(json!({
                "supported": supported_versions(),
                "requested": version,
            })),
        }
    }
}

/// Validates the 2026-07-28 request-metadata headers against the request body.
/// Returns `Err(HeaderError)` when a required header is missing, malformed, or
/// disagrees with the body.
fn validate_request_headers(
    headers: &HeaderMap,
    method: &str,
    request: &RpcRequest,
) -> Result<(), HeaderError> {
    // The protocol-version header is REQUIRED on every request.
    let Some(header_version) = headers
        .get(HDR_PROTOCOL_VERSION)
        .and_then(|value| value.to_str().ok())
    else {
        return Err(HeaderError::mismatch(
            "Missing required header: MCP-Protocol-Version",
        ));
    };
    if !SUPPORTED_VERSIONS.contains(&header_version) {
        return Err(HeaderError::unsupported_version(header_version));
    }

    // The header must match the version the client put in the body's `_meta`.
    let meta_version = request
        .params
        .as_ref()
        .and_then(|params| params.get("_meta"))
        .and_then(|meta| meta.get(META_PROTOCOL_VERSION))
        .and_then(|value| value.as_str());
    if meta_version != Some(header_version) {
        return Err(HeaderError::mismatch(
            "MCP-Protocol-Version header does not match the request body _meta",
        ));
    }

    // The method header is REQUIRED and must match the body's method.
    let Some(header_method) = headers
        .get(HDR_METHOD)
        .and_then(|value| value.to_str().ok())
    else {
        return Err(HeaderError::mismatch("Missing required header: Mcp-Method"));
    };
    if header_method != method {
        return Err(HeaderError::mismatch(format!(
            "Mcp-Method header '{}' does not match body method '{}'",
            header_method, method
        )));
    }

    // tools/call must carry the tool name in a Mcp-Name header matching the body.
    if method == "tools/call" {
        let Some(header_name) = headers.get(HDR_NAME).and_then(|value| value.to_str().ok()) else {
            return Err(HeaderError::mismatch("Missing required header: Mcp-Name"));
        };
        let decoded = match decode_header_value(header_name) {
            Ok(decoded) => decoded,
            Err(err) => {
                return Err(HeaderError::mismatch(format!(
                    "Invalid Mcp-Name header: {}",
                    err
                )));
            }
        };
        let body_name = request
            .params
            .as_ref()
            .and_then(|params| params.get("name"))
            .and_then(|value| value.as_str());
        if body_name != Some(decoded.as_str()) {
            return Err(HeaderError::mismatch(
                "Mcp-Name header does not match the body tool name",
            ));
        }
    }

    Ok(())
}

/// Decodes a `Mcp-Name` (or `Mcp-Param-*`) header value, unwrapping the
/// Base64 sentinel (`=?base64?…?=`) when present, per the 2026-07-28 value
/// encoding rules.
fn decode_header_value(value: &str) -> Result<String, String> {
    if let Some(rest) = value.strip_prefix("=?base64?") {
        let encoded = rest
            .strip_suffix("?=")
            .ok_or_else(|| "missing base64 sentinel suffix".to_string())?;
        let bytes = BASE64_STANDARD
            .decode(encoded)
            .map_err(|err| format!("invalid base64 payload: {err}"))?;
        String::from_utf8(bytes).map_err(|err| format!("payload is not valid UTF-8: {err}"))
    } else {
        Ok(value.to_string())
    }
}
pub fn json_ok(id: Value, result: Value) -> Json<RpcResponse> {
    Json(RpcResponse {
        jsonrpc: "2.0",
        id,
        result,
    })
}

pub fn json_ok_status(id: Value, result: Value, status: StatusCode) -> Response {
    (status, json_ok(id, result)).into_response()
}

pub fn json_error(id: Value, code: i64, message: String) -> Json<RpcErrorResponse> {
    Json(RpcErrorResponse {
        jsonrpc: "2.0",
        id,
        error: RpcErrorBody::new(code, message),
    })
}

/// A JSON-RPC error response with a specific HTTP status and optional
/// structured `data` (used by `-32020` / `-32022`).
pub fn json_error_with(
    id: Value,
    status: StatusCode,
    code: i64,
    message: impl Into<String>,
    data: Option<Value>,
) -> Response {
    let error = match data {
        Some(data) => RpcErrorBody::with_data(code, message, data),
        None => RpcErrorBody::new(code, message),
    };
    (
        status,
        Json(RpcErrorResponse {
            jsonrpc: "2.0",
            id,
            error,
        }),
    )
        .into_response()
}

/// Stamps `resultType: "complete"` onto a result object. Every result this
/// server returns is a complete (non-interim) result.
fn complete(result: Value) -> Value {
    match result {
        Value::Object(mut object) => {
            object.insert("resultType".to_string(), json!("complete"));
            Value::Object(object)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_build_client_config_claude() {
        let config = build_client_config("claude", "localhost", 8080).unwrap();
        let expected = json!({
            "mcpServers": {
                "pcli2": {
                    "command": "npx",
                    "args": ["-y", "mcp-remote", "http://localhost:8080/mcp"]
                }
            }
        });
        assert_eq!(config, expected);
    }

    #[test]
    fn test_build_client_config_qwen_code() {
        let config = build_client_config("qwen-code", "localhost", 8080).unwrap();
        let expected = json!({
            "mcpServers": {
                "pcli2": {
                    "command": "npx",
                    "args": ["-y", "mcp-remote", "http://localhost:8080/mcp"]
                }
            }
        });
        assert_eq!(config, expected);
    }

    #[test]
    fn test_build_client_config_qwen_agent() {
        let config = build_client_config("qwen-agent", "localhost", 8080).unwrap();
        let expected = json!({
            "mcpServers": {
                "pcli2": {
                    "command": "npx",
                    "args": ["-y", "mcp-remote", "http://localhost:8080/mcp"]
                }
            }
        });
        assert_eq!(config, expected);
    }

    #[test]
    fn test_build_client_config_unsupported() {
        let result = build_client_config("unsupported-client", "localhost", 8080);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Unsupported client")
        );
    }

    #[test]
    fn test_parse_rpc_request_valid() {
        let json_input = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "test_method",
            "params": {"key": "value"}
        });

        let result = parse_rpc_request(json_input);
        assert!(result.is_ok());

        let request = result.unwrap();
        assert_eq!(request.jsonrpc, Some("2.0".to_string()));
        assert_eq!(request.id, Some(json!(1)));
        assert_eq!(request.method, Some("test_method".to_string()));
        assert_eq!(request.params, Some(json!({"key": "value"})));
    }

    #[test]
    fn test_parse_rpc_request_missing_method() {
        let json_input = json!({
            "jsonrpc": "2.0",
            "id": 1
        });

        let result = parse_rpc_request(json_input);
        assert!(result.is_ok());

        let request = result.unwrap();
        assert_eq!(request.method, None);
    }

    #[test]
    fn test_parse_rpc_request_invalid_json() {
        let json_input = json!([]);

        let result = parse_rpc_request(json_input);
        assert!(result.is_err());
    }

    #[test]
    fn test_json_ok() {
        let id = json!(1);
        let result = json!({"test": "value"});
        let response = json_ok(id, result);

        assert_eq!(response.jsonrpc, "2.0");
        assert_eq!(response.id, json!(1));
        assert_eq!(response.result, json!({"test": "value"}));
    }

    #[test]
    fn test_json_error() {
        let id = json!(1);
        let response = json_error(id, -32601, "Method not found".to_string());

        assert_eq!(response.jsonrpc, "2.0");
        assert_eq!(response.id, json!(1));
        assert_eq!(response.error.code, -32601);
        assert_eq!(response.error.message, "Method not found");
    }
}
