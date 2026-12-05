//! `icloud-mcp serve`: MCP over streamable HTTP, behind a bearer token.

use crate::icloud::ICloud;
use crate::paths::Paths;
use crate::tokens::Verifier;
use crate::tools::Tools;
use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

#[derive(clap::Args, Clone)]
pub struct ServeArgs {
    /// Address to listen on. Keep it on localhost behind a reverse proxy that adds HTTPS.
    #[arg(long, env = "ICLOUD_MCP_LISTEN", default_value = "127.0.0.1:8787")]
    pub listen: SocketAddr,
    /// Host names clients use to reach the server, when the proxy passes the original Host.
    /// Can be given more than once.
    #[arg(long = "allowed-host", env = "ICLOUD_MCP_ALLOWED_HOSTS", value_delimiter = ',')]
    pub allowed_hosts: Vec<String>,
    /// Minutes between background syncs with iCloud.
    #[arg(long, env = "ICLOUD_MCP_SYNC_MINUTES", default_value_t = 5)]
    pub sync_minutes: u64,
    /// Time zone for dates in tools, such as Europe/Berlin. Defaults to the server's.
    #[arg(long, env = "ICLOUD_MCP_TIMEZONE")]
    pub timezone: Option<String>,
    /// Largest file, in megabytes, that Drive and mail tools pass inline.
    #[arg(long, env = "ICLOUD_MCP_MAX_FILE_MB", default_value_t = 10)]
    pub max_file_mb: u64,
}

pub struct AppState {
    pub paths: Paths,
    pub icloud: Arc<ICloud>,
    pub wechat: Arc<crate::wechat::store::Store>,
    pub tz: jiff::tz::TimeZone,
    pub max_file_bytes: u64,
}

pub fn serve(paths: Paths, args: ServeArgs) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "icloud_mcp=info,rmcp=warn".into()),
        )
        .init();
    paths.ensure()?;
    let tz = match &args.timezone {
        Some(name) => {
            let tz = jiff::tz::TimeZone::get(name)
                .with_context(|| format!("{name} isn't a known time zone"))?;
            // All-day events and reminders are read in the process's own zone by the engine,
            // so the process takes the chosen zone too. Set before any thread starts.
            std::env::set_var("TZ", name);
            tz
        }
        None => jiff::tz::TimeZone::system(),
    };
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(run(paths, args, tz))
}

async fn run(paths: Paths, args: ServeArgs, tz: jiff::tz::TimeZone) -> Result<()> {
    let verifier = Arc::new(Verifier::new(paths.clone()));
    if verifier.count() == 0 {
        tracing::warn!(
            "no access tokens exist, so every request will be refused. \
             Make one with: icloud-mcp token create --name <name>"
        );
    }
    if !args.listen.ip().is_loopback() {
        tracing::warn!(
            "listening on {}, which isn't localhost. Tokens travel in the clear unless HTTPS is in front.",
            args.listen
        );
    }

    let icloud = ICloud::open(paths.clone())?;
    if !icloud.signed_in() {
        tracing::warn!("iCloud isn't signed in. Run icloud-mcp login; the server picks it up.");
    }
    let wechat = Arc::new(crate::wechat::store::Store::open(&paths.wechat())?);
    tokio::spawn(crate::wechat::prune_daily(wechat.clone()));
    let state = Arc::new(AppState {
        paths: paths.clone(),
        icloud: icloud.clone(),
        wechat: wechat.clone(),
        tz,
        max_file_bytes: args.max_file_mb * 1024 * 1024,
    });

    tokio::spawn(icloud.clone().run(Duration::from_secs(args.sync_minutes.max(1) * 60)));
    tokio::spawn(icloud.clone().index_drive());
    {
        let verifier = verifier.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                verifier.flush();
            }
        });
    }

    let mut hosts: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "[::1]".into()];
    hosts.extend(args.allowed_hosts.iter().filter(|h| !h.is_empty()).cloned());
    // Base64 inflates a file by a third; leave room for the rest of the request.
    let body_limit = (args.max_file_mb as usize * 1024 * 1024) * 4 / 3 + 1024 * 1024;
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(hosts)
        .with_max_request_body_bytes(body_limit)
        .with_sse_keep_alive(Some(Duration::from_secs(25)));
    let tools_state = state.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(Tools::new(tools_state.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    );

    let app = axum::Router::new()
        .nest_service("/mcp", mcp)
        .route(
            "/wechat/ingest",
            axum::routing::post(crate::wechat::ingest)
                .with_state(wechat)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .layer(middleware::from_fn_with_state(verifier.clone(), require_token))
        .route("/healthz", axum::routing::get(|| async { "ok" }));

    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("Couldn't listen on {}", args.listen))?;
    tracing::info!("serving MCP at http://{}/mcp", args.listen);
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let shutdown = async {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            () = shutdown => {}
            _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending::<()>().await } } => {}
        }
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    verifier.flush();
    Ok(())
}

/// Refuses any request without a valid token, before MCP sees it.
async fn require_token(
    State(verifier): State<Arc<Verifier>>,
    req: Request,
    next: Next,
) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, rest) = v.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
        });
    let name = presented.and_then(|t| verifier.check(t));
    match name {
        Some(name) => {
            tracing::debug!(client = %name, "authorized");
            next.run(req).await
        }
        None => {
            // A pause on failures slows guessing, without holding up valid clients.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let mut resp = (StatusCode::UNAUTHORIZED, "A valid access token is required.\n")
                .into_response();
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer realm=\"icloud-mcp\""),
            );
            resp
        }
    }
}
