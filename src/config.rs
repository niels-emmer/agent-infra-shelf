//! Environment configuration for shelf.

use anyhow::Result;

pub const DEFAULT_PORT: u16 = 8795;
pub const DEFAULT_PUBLIC_BASE_URL: &str = "http://192.0.2.10:8795";
pub const DEFAULT_DB_PATH: &str = "/data/shelf.db";
pub const DEFAULT_BLOB_DIR: &str = "/data/blobs";
/// Largest single blob accepted (32 MiB).
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 32 * 1024 * 1024;
/// Quota for the whole store (1 GiB).
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub bind: String,
    pub public_base_url: String,
    pub db_path: String,
    pub blob_dir: String,
    pub max_blob_bytes: u64,
    pub max_total_bytes: u64,
    pub token: String,
}

impl Config {
    /// Read configuration from the environment. Fails closed without a token.
    pub fn from_env() -> Result<Self> {
        let port = agent_infra_kit::cli::port(DEFAULT_PORT);
        let bind = format!("{}:{}", agent_infra_kit::cli::bind_host(), port);
        let public_base_url = agent_infra_kit::cli::public_base_url(DEFAULT_PUBLIC_BASE_URL);
        let db_path = env_string("DB_PATH", DEFAULT_DB_PATH);
        let blob_dir = env_string("BLOB_DIR", DEFAULT_BLOB_DIR);
        let max_blob_bytes =
            agent_infra_kit::cli::env_or("MAX_BLOB_BYTES", DEFAULT_MAX_BLOB_BYTES).max(1);
        let max_total_bytes =
            agent_infra_kit::cli::env_or("MAX_TOTAL_BYTES", DEFAULT_MAX_TOTAL_BYTES).max(1);
        let token = agent_infra_kit::token::load_token()?;
        Ok(Self {
            port,
            bind,
            public_base_url,
            db_path,
            blob_dir,
            max_blob_bytes,
            max_total_bytes,
            token,
        })
    }
}

fn env_string(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}
