use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use clap::Subcommand;
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use wrfcoin_cli::errors::{CliError, CliErrorCode};
use wrfcoin_cli::storage_node::{ContentId, StorageNodeClient, STORAGE_URL_ENV};

#[derive(Subcommand)]
pub enum StorageCommands {
    /// List the storage networks the storage node knows, and whether each is usable
    List,
    /// Show storage network status
    Status {
        /// Network name
        network: Option<String>,
    },
    /// Show what the storage node has stored on a network
    Capacity {
        /// Network name
        network: String,
    },
    /// Store text, or a file with --file, on the storage node
    Store {
        /// Text to store, or the path of the file to store with --file
        data: String,
        /// Target network, for example ipfs (default: the node's own default)
        network: Option<String>,
        /// Treat DATA as the path of a file and store its bytes
        #[clap(long)]
        file: bool,
        /// Content type (default: text/plain, or application/octet-stream with --file)
        #[clap(long)]
        content_type: Option<String>,
    },
    /// Retrieve data from the storage node
    Retrieve {
        /// Content id as provider:hash, or the hash alone followed by its network
        hash: String,
        /// Source network
        network: Option<String>,
        /// Write the bytes to this new file (an existing file is not overwritten)
        #[clap(long, short)]
        output: Option<PathBuf>,
    },
}

/// `storage` talks to storage-providers' `storage-node`, named by
/// `WRFCOIN_STORAGE_API_URL`; without it every subcommand is unavailable.
pub async fn handle_storage_command(command: &StorageCommands) -> Result<Value> {
    let node = StorageNodeClient::from_env()?;
    let mut out = handle_storage_inner(&node, command).await?;
    out["target"] = json!({
        "service": "storage-providers storage-node",
        "base_url": node.base_url(),
        "env_var": STORAGE_URL_ENV,
    });
    Ok(out)
}

/// The entry for `network` in a node answer, or a refusal naming the ones it has.
fn provider_entry(answer: &Value, network: &str) -> Result<Value> {
    let entries = answer["providers"].as_array().map(Vec::as_slice).unwrap_or_default();
    entries.iter().find(|p| p["name"] == network).cloned().ok_or_else(|| {
        let known: Vec<_> = entries.iter().filter_map(|p| p["name"].as_str()).collect();
        CliError::new(
            CliErrorCode::NotFound,
            format!("the storage node has no network named {network} (it has: {})", known.join(", ")),
        )
        .into()
    })
}

async fn handle_storage_inner(node: &StorageNodeClient, command: &StorageCommands) -> Result<Value> {
    match command {
        StorageCommands::List | StorageCommands::Status { network: None } => {
            let health = node.health().await?;
            Ok(json!({
                "summary": "Storage networks, as the storage node reports them",
                "status": health["status"],
                "providers": health["providers"],
            }))
        },
        StorageCommands::Status { network: Some(network) } => {
            let entry = provider_entry(&node.health().await?, network)?;
            Ok(json!({ "summary": format!("Storage status of {network}"), "providers": [entry] }))
        },
        StorageCommands::Capacity { network } => Ok(json!({
            "summary": format!("Use of {network} recorded by the storage node; it does not publish a capacity"),
            "network": network,
            "capacity": Value::Null,
            "usage": provider_entry(&node.stats().await?, network)?,
        })),
        StorageCommands::Store { data, network, file, content_type } => {
            let bytes = if *file {
                std::fs::read(data).with_context(|| format!("could not read {data}"))?
            } else {
                data.clone().into_bytes()
            };
            let default_type = if *file { "application/octet-stream" } else { "text/plain; charset=utf-8" };
            let stored = node
                .store(&bytes, content_type.as_deref().unwrap_or(default_type), network.as_deref())
                .await?;
            Ok(json!({
                "summary": format!("Stored {} bytes as {}", stored.size, stored.content_id),
                "content_id": stored.content_id.to_string(),
                "provider": stored.content_id.provider,
                "size": stored.size,
                "timestamp": stored.timestamp,
            }))
        },
        StorageCommands::Retrieve { hash, network, output } => {
            let id = ContentId::parse(hash, network.as_deref())?;
            let bytes = node.retrieve(&id).await?;
            let mut out = json!({
                "summary": format!("Retrieved {} bytes of {id}", bytes.len()),
                "content_id": id.to_string(),
                "size": bytes.len(),
            });
            if let Some(path) = output {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .and_then(|mut file| file.write_all(&bytes))
                    .with_context(|| format!("could not write a new file at {}", path.display()))?;
                out["output"] = json!(path.display().to_string());
            } else {
                let (encoding, text) = match String::from_utf8(bytes) {
                    Ok(text) => ("utf8", text),
                    Err(err) => ("base64", STANDARD.encode(err.as_bytes())),
                };
                out["encoding"] = json!(encoding);
                out["data"] = json!(text);
            }
            Ok(out)
        },
    }
}
