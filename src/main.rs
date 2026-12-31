use agent_infra_kit::sqlite::Db;
use anyhow::{anyhow, Result};
use base64::Engine as _;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use shelf::app::{build_router, build_state};
use shelf::config::Config;
use shelf::store::{Store, StoreConfig};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "shelf",
    version,
    about = "Content-addressed blob store for agents — sha256-keyed files with TTLs, labels and a byte quota"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP + MCP server (default).
    Serve,
    /// Probe the local health endpoint (container healthcheck).
    Healthcheck,
    /// Print the version.
    Version,
    /// Store a local file via the HTTP API (POST /v1/blobs, base64 JSON).
    Put {
        file: String,
        #[arg(long)]
        content_type: Option<String>,
        #[arg(long)]
        filename: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long = "label")]
        labels: Vec<String>,
        #[arg(long)]
        ttl_seconds: Option<u64>,
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Show one blob's metadata.
    Meta {
        sha256: String,
        #[arg(long)]
        base_url: Option<String>,
    },
    /// List blobs.
    List {
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Delete a blob.
    Rm {
        sha256: String,
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Show store usage numbers.
    Stats {
        #[arg(long)]
        base_url: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    agent_infra_kit::cli::init_logging("shelf=info,tower_http=warn");
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(Config::from_env()?).await,
        Command::Healthcheck => agent_infra_kit::cli::healthcheck(agent_infra_kit::cli::port(8795)),
        Command::Version => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Put {
            file,
            content_type,
            filename,
            owner,
            labels,
            ttl_seconds,
            base_url,
        } => {
            let bytes = std::fs::read(&file)?;
            let mut body = json!({
                "content_base64": base64::engine::general_purpose::STANDARD.encode(&bytes)
            });
            let filename = filename.or_else(|| {
                Path::new(&file)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            });
            if let Some(filename) = filename {
                body["filename"] = json!(filename);
            }
            if let Some(content_type) = content_type {
                body["content_type"] = json!(content_type);
            }
            if let Some(owner) = owner {
                body["owner"] = json!(owner);
            }
            if !labels.is_empty() {
                body["labels"] = json!(labels);
            }
            if let Some(ttl) = ttl_seconds {
                body["ttl_seconds"] = json!(ttl);
            }
            api_call("POST", &format!("{}/v1/blobs", base(base_url)), Some(&body))
        }
        Command::Meta { sha256, base_url } => api_call(
            "GET",
            &format!("{}/v1/blobs/{}/meta", base(base_url), sha256),
            None,
        ),
        Command::List {
            label,
            owner,
            limit,
            base_url,
        } => {
            let mut query: Vec<String> = Vec::new();
            if let Some(label) = label {
                query.push(format!("label={}", percent_encode(&label)));
            }
            if let Some(owner) = owner {
                query.push(format!("owner={}", percent_encode(&owner)));
            }
            if let Some(limit) = limit {
                query.push(format!("limit={limit}"));
            }
            let suffix = if query.is_empty() {
                String::new()
            } else {
                format!("?{}", query.join("&"))
            };
            api_call("GET", &format!("{}/v1/blobs{suffix}", base(base_url)), None)
        }
        Command::Rm { sha256, base_url } => api_call(
            "DELETE",
            &format!("{}/v1/blobs/{}", base(base_url), sha256),
            None,
        ),
        Command::Stats { base_url } => {
            api_call("GET", &format!("{}/v1/stats", base(base_url)), None)
        }
    }
}

fn base(flag: Option<String>) -> String {
    flag.or_else(|| std::env::var("SHELF_BASE_URL").ok())
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", agent_infra_kit::cli::port(8795)))
}

fn api_call(method: &str, url: &str, body: Option<&Value>) -> Result<()> {
    let token = agent_infra_kit::token::load_token()?;
    let resp = agent_infra_kit::simple_http::request(method, url, Some(&token), body)
        .map_err(|e| anyhow!("request failed: {e}"))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&resp.body).unwrap_or(resp.text.clone())
    );
    if !(200..300).contains(&resp.status) {
        anyhow::bail!("HTTP {}", resp.status);
    }
    Ok(())
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

async fn serve(cfg: Config) -> Result<()> {
    let db = Db::open(&cfg.db_path)?;
    let store = Arc::new(Store::new(
        db,
        StoreConfig {
            blob_dir: cfg.blob_dir.clone().into(),
            max_blob_bytes: cfg.max_blob_bytes,
            max_total_bytes: cfg.max_total_bytes,
            public_base_url: cfg.public_base_url.clone(),
        },
    )?);
    let sweep_store = store.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match sweep_store.sweep() {
                Ok(deleted) if deleted > 0 => tracing::info!(deleted, "swept expired blobs"),
                Ok(_) => {}
                Err(err) => tracing::warn!(%err, "blob sweep failed"),
            }
        }
    });

    let state = build_state(store, cfg.token.clone(), &cfg.public_base_url);
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(&cfg.bind).await?;
    tracing::info!(bind = %cfg.bind, db = %cfg.db_path, blob_dir = %cfg.blob_dir, "shelf listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(agent_infra_kit::http::shutdown_signal())
        .await?;
    Ok(())
}
