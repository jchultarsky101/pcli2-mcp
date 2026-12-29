use crate::AppState;
use crate::Metrics;
use crate::cli::{ARG_HOST, ARG_PORT, ARG_READ_ONLY, ARG_TOKEN, DEFAULT_HOST};
use crate::compat;
use crate::mcp::authed_mcp;
use crate::pcli::pcli2_executable;
use crate::thumbnail::{ThumbnailCache, ThumbnailCacheConfig, default_cache_dir};
use anyhow::{Result, anyhow};
use axum::body::Body;
use axum::response::Response;
use axum::{
    BoxError, Json, Router,
    error_handling::HandleErrorLayer,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use clap::ArgMatches;
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use std::io::IsTerminal;
use std::sync::Arc;
use std::time::Duration;
use tower::{ServiceBuilder, timeout::TimeoutLayer};
use tracing::{debug, info, warn};

const SERVER_NAME: &str = "mcp-http-server";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_REQUEST_BYTES: usize = 1_048_576;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(crate::pcli::PCLI2_TIMEOUT.as_secs() + 10);
const THUMBNAIL_TTL: Duration = Duration::from_secs(24 * 60 * 60); // 24 hours

pub async fn run_server(matches: &ArgMatches) -> Result<()> {
    let host = matches
        .get_one::<String>(ARG_HOST)
        .map(String::as_str)
        .unwrap_or(DEFAULT_HOST);
    let port = *matches
        .get_one::<u16>(ARG_PORT)
        .ok_or_else(|| anyhow!("missing port"))?;
    let read_only = *matches.get_one::<bool>(ARG_READ_ONLY).unwrap_or(&false);
    // A bearer token may come from --token or fall back to the MCP_TOKEN
    // environment variable.
    let token = matches
        .get_one::<String>(ARG_TOKEN)
        .cloned()
        .or_else(|| std::env::var("MCP_TOKEN").ok().filter(|v| !v.is_empty()));

    print_banner();

    if token.is_some() {
        info!("🔐 Bearer-token authentication is enforced on /mcp");
    }
    if read_only {
        info!("🔒 Server is running in read-only mode (mutations refused)");
    }

    // Initialize thumbnail cache
    let thumbnail_cache = match default_cache_dir() {
        Ok(cache_dir) => {
            let config = ThumbnailCacheConfig::new(cache_dir, THUMBNAIL_TTL, host, port);
            match ThumbnailCache::new(config) {
                Ok(cache) => {
                    info!("Thumbnail cache initialized at {:?}", cache.cache_dir());
                    Some(cache)
                }
                Err(err) => {
                    warn!("Failed to initialize thumbnail cache: {}", err);
                    None
                }
            }
        }
        Err(err) => {
            warn!("Could not determine thumbnail cache directory: {}", err);
            None
        }
    };

    // Startup self-check: is pcli2 present, is it at/above the minimum version
    // this tool table needs, and are the newest subcommand groups it exposes
    // present on this binary? See `compat` for the rationale. The check is
    // offline (only `pcli2 --version`/`--help`) and bypassable via
    // `PCLI2_MCP_NO_STARTUP_CHECK`.
    let status = if compat::disabled() {
        info!("pcli2 startup check disabled via {}", compat::DISABLE_ENV);
        compat::Report::skipped()
    } else {
        compat::check(&pcli2_executable()).await
    };

    // A missing pcli2 binary is the one case that stops the start: a server that
    // wraps a CLI which isn't there cannot function.
    if !status.present {
        return Err(anyhow!(
            "could not start: pcli2 was not found ({:?}). This MCP server wraps the pcli2 CLI \
             and cannot run without it. Install pcli2 and make sure it is on PATH or set PCLI2_BIN. \
             (Bypass this check with {}=1.)",
            status.binary,
            compat::DISABLE_ENV
        ));
    }

    if compat::disabled() {
        // Nothing was checked, so there is nothing to report.
    } else if status.ok() {
        info!(
            "✅ pcli2 {} detected - supported; {}/{} expected subcommand groups present",
            status.version_string(),
            status.present_anchors(),
            compat::ANCHORS.len()
        );
    } else {
        warn!(
            "⚠️  pcli2 {} present but issues: {}",
            status.version_string(),
            status.instructions()
        );
    }

    let state = AppState {
        server_name: SERVER_NAME.to_string(),
        server_version: APP_VERSION.to_string(),
        thumbnail_cache: Arc::new(thumbnail_cache),
        token,
        read_only,
        pcli2_status: status,
        metrics: Arc::new(Metrics::default()),
    };

    let app = build_router(state);

    let bind_addr = format!("{host}:{port}");
    info!("listening on http://{}", bind_addr);
    debug!("MCP server bound to {}", bind_addr);
    info!("Press Ctrl+C to stop the server");

    axum::serve(
        tokio::net::TcpListener::bind(&bind_addr).await?,
        app.into_make_service(),
    )
    .await?;

    Ok(())
}

/// The complete HTTP surface. Separate from [`run_server`] so tests exercise the
/// real routes: axum rejects an invalid path only when the router is built.
fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/metrics", get(metrics))
        .route("/mcp", post(authed_mcp).fallback(method_not_allowed))
        .route("/thumbnail/{cache_key}", get(serve_thumbnail))
        .with_state(state)
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(|error: BoxError| async move {
                    if error.is::<tower::timeout::error::Elapsed>() {
                        (StatusCode::REQUEST_TIMEOUT, "Request timed out")
                    } else {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Unhandled internal error",
                        )
                    }
                }))
                .layer(TimeoutLayer::new(REQUEST_TIMEOUT))
                .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES)),
        )
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

/// Liveness/readiness probe: 200 once the server is up and the pcli2 binary it
/// wraps is present, 503 otherwise. `/health` stays a bare liveness check.
async fn ready(State(state): State<AppState>) -> impl IntoResponse {
    if state.pcli2_status.present {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "pcli2 binary not found")
    }
}

/// Operational counters (requests, tool calls, JSON-RPC errors) as JSON.
async fn metrics(State(state): State<AppState>) -> impl IntoResponse {
    (StatusCode::OK, Json(state.metrics.snapshot()))
}

/// The 2026-07-28 revision is stateless and POST-only on `/mcp`: GET/DELETE
/// are not supported, so they get an explicit 405 rather than axum's default.
async fn method_not_allowed() -> impl IntoResponse {
    (StatusCode::METHOD_NOT_ALLOWED, "Use POST for /mcp")
}

async fn serve_thumbnail(
    Path(cache_key): Path<String>,
    state: State<AppState>,
) -> impl IntoResponse {
    let Some(cache) = state.thumbnail_cache.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Thumbnail cache not available",
        )
            .into_response();
    };

    match cache.load_thumbnail(&cache_key) {
        Ok(data) => {
            let mut response = Response::new(Body::from(data));
            response
                .headers_mut()
                .insert(CONTENT_TYPE, "image/png".parse().unwrap());
            response
                .headers_mut()
                .insert(CACHE_CONTROL, "public, max-age=3600".parse().unwrap());
            response
        }
        Err(err) => {
            debug!("Failed to serve thumbnail {}: {}", cache_key, err);
            (
                StatusCode::NOT_FOUND,
                format!("Thumbnail not found: {}", err),
            )
                .into_response()
        }
    }
}

fn print_banner() {
    let ascii = [
        "██████╗  ██████╗██╗     ██╗██████╗     ███╗   ███╗ ██████╗██████╗ ",
        "██╔══██╗██╔════╝██║     ██║╚════██╗    ████╗ ████║██╔════╝██╔══██╗",
        "██████╔╝██║     ██║     ██║ █████╔╝    ██╔████╔██║██║     ██████╔╝",
        "██╔═══╝ ██║     ██║     ██║██╔═══╝     ██║╚██╔╝██║██║     ██╔═══╝ ",
        "██║     ╚██████╗███████╗██║███████╗    ██║ ╚═╝ ██║╚██████╗██║     ",
        "╚═╝      ╚═════╝╚══════╝╚═╝╚══════╝    ╚═╝     ╚═╝ ╚═════╝╚═╝     ",
    ];
    let use_color = std::io::stdout().is_terminal();

    for line in ascii {
        if use_color {
            println!("{}", gradient_line(line));
        } else {
            println!("{}", line);
        }
    }
    if use_color {
        println!(
            "{}",
            gradient_line("          Model Context Protocol Server for PCLI2           ")
        );
    } else {
        println!("          Model Context Protocol Server for PCLI2           ");
    }

    // Center the version string to match the width of the banner
    let version_text = format!("Version {}", APP_VERSION);
    let banner_width: usize = 67; // Width of the banner lines
    let text_len = version_text.len();
    let padding = if text_len < banner_width {
        (banner_width - text_len) / 2
    } else {
        0
    };
    let centered_version = format!(
        "{}{}{}",
        " ".repeat(padding),
        version_text,
        " ".repeat(banner_width - text_len - padding)
    );

    if use_color {
        println!("{}", gradient_line(&centered_version));
    } else {
        println!("{}", centered_version);
    }
    println!();
}

fn gradient_line(line: &str) -> String {
    let start = (36u8, 144u8, 255u8);
    let end = (255u8, 120u8, 48u8);
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len().max(1);
    let mut out = String::new();

    for (i, ch) in chars.iter().enumerate() {
        let t = if len == 1 {
            0.0
        } else {
            i as f32 / (len - 1) as f32
        };
        let r = lerp(start.0, end.0, t);
        let g = lerp(start.1, end.1, t);
        let b = lerp(start.2, end.2, t);
        out.push_str(&format!("\x1b[38;2;{};{};{}m{}", r, g, b, ch));
    }
    out.push_str("\x1b[0m");
    out
}

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    let af = a as f32;
    let bf = b as f32;
    (af + (bf - af) * t) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt; // for `oneshot`

    fn test_state(status: compat::Report) -> AppState {
        AppState {
            server_name: SERVER_NAME.to_string(),
            server_version: APP_VERSION.to_string(),
            thumbnail_cache: Arc::new(None),
            token: None,
            read_only: false,
            pcli2_status: status,
            metrics: Arc::new(Metrics::default()),
        }
    }

    async fn get_path(status: compat::Report, uri: &str) -> (StatusCode, String) {
        let response = build_router(test_state(status))
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let code = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (code, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn test_health_endpoint() {
        let (code, body) = get_path(compat::Report::default(), "/health").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn test_thumbnail_route_captures_the_key() {
        // 503 comes from the handler (no cache here); a 404 would mean no route matched.
        let (code, _) = get_path(compat::Report::default(), "/thumbnail/some-key").await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn test_ready_when_startup_check_is_skipped() {
        let (code, _) = get_path(compat::Report::skipped(), "/ready").await;
        assert_eq!(code, StatusCode::OK);
        let (code, _) = get_path(compat::Report::default(), "/ready").await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn test_lerp() {
        // Test edge cases
        assert_eq!(lerp(0, 100, 0.0), 0);
        assert_eq!(lerp(0, 100, 1.0), 100);
        assert_eq!(lerp(0, 100, 0.5), 50);

        // Test with different values
        assert_eq!(lerp(50, 150, 0.5), 100);
        assert_eq!(lerp(10, 20, 0.3), 13); // Approximation due to integer conversion
    }

    #[test]
    fn test_gradient_line() {
        let input = "test";
        let result = gradient_line(input);
        // Check that the result contains ANSI color codes
        assert!(result.contains("\x1b[38;2;")); // Start of RGB color code
        assert!(result.ends_with("\x1b[0m")); // Reset code at the end
    }
}
