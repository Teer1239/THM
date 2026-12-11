//! The `storage-monitor` program: runs the web server and has admin commands.
//!
//! On first start it creates the data folder, generates secret keys in
//! `<data dir>/secrets/` and creates the encrypted database.
//!
//! Examples:
//!   storage-monitor serve
//!   storage-monitor device add opslag-1
//!   storage-monitor device list

use anyhow::Context;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use storage_monitor::{AppState, api, db, devices, secrets};

/// `clap` turns this struct into a command-line parser, including `--help`.
#[derive(Parser)]
#[command(version, about = "Temperature and humidity monitor for a storage unit")]
struct Cli {
    /// Folder for the database and the `secrets/` folder. Created if missing.
    #[arg(long, env = "THM_DATA_DIR", default_value = "data", global = true)]
    data_dir: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the web server.
    Serve {
        /// Address to listen on. Keep this on 127.0.0.1: Tailscale Funnel
        /// forwards public traffic to it, so the app is never exposed directly.
        #[arg(long, env = "THM_LISTEN", default_value = "127.0.0.1:8080")]
        listen: String,
    },
    /// Manage sensor devices and their API keys.
    #[command(subcommand)]
    Device(DeviceCommand),
    /// Check that the server answers (used by the container's health check).
    Healthcheck {
        #[arg(long, env = "THM_LISTEN", default_value = "127.0.0.1:8080")]
        listen: String,
    },
}

#[derive(Subcommand)]
enum DeviceCommand {
    /// Add a device and print its API key (shown only once).
    Add { name: String },
    /// List all devices.
    List,
    /// Give a device a new API key; the old one stops working.
    Rotate { name: String },
    /// Block a device from uploading.
    Revoke { name: String },
}

// `#[tokio::main]` starts the async runtime that runs the web server.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Log to the terminal (and to the systemd journal on the Pi).
    // Set RUST_LOG=debug for more detail.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "storage_monitor=info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();

    // The health check must not touch the database or the secrets.
    if let Command::Healthcheck { listen } = &cli.command {
        return healthcheck(listen);
    }

    // Only the user the program runs as may look inside the data folder.
    secrets::create_private_dir(&cli.data_dir)?;
    let secrets = secrets::load_or_create(&cli.data_dir.join("secrets"))?;
    let db_path = cli.data_dir.join("storage-monitor.db");
    let pool = db::connect(&db_path.to_string_lossy(), &secrets.db_key).await?;

    match cli.command {
        Command::Serve { listen } => {
            let app = api::router(AppState::new(pool))
                .layer(tower_http::trace::TraceLayer::new_for_http());
            let listener = tokio::net::TcpListener::bind(&listen)
                .await
                .with_context(|| format!("could not listen on {listen}"))?;
            tracing::info!("listening on http://{listen}");
            axum::serve(listener, app).await?;
        }
        Command::Healthcheck { .. } => unreachable!("handled above"),
        Command::Device(cmd) => match cmd {
            DeviceCommand::Add { name } => {
                let key = devices::add(&pool, &name).await?;
                print_key(&name, &key);
            }
            DeviceCommand::Rotate { name } => {
                let key = devices::rotate(&pool, &name).await?;
                print_key(&name, &key);
            }
            DeviceCommand::Revoke { name } => {
                devices::revoke(&pool, &name).await?;
                println!("Device '{name}' revoked.");
            }
            DeviceCommand::List => {
                let list = devices::list(&pool).await?;
                if list.is_empty() {
                    println!("No devices yet. Add one with: storage-monitor device add <name>");
                }
                for d in list {
                    let status = if d.revoked_at.is_some() {
                        "revoked"
                    } else {
                        "active"
                    };
                    let seen = d
                        .last_seen_at
                        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                        .map(|t| t.to_rfc3339())
                        .unwrap_or_else(|| "never".into());
                    println!("{:<20} {:<8} last seen: {seen}", d.name, status);
                }
            }
        },
    }
    Ok(())
}

/// Asks `GET /health` on the local server and fails unless it answers 200.
/// Uses a plain TCP connection so the container image needs no curl.
fn healthcheck(listen: &str) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    // Inside the container the server listens on 0.0.0.0; connect to localhost.
    let addr = listen.replace("0.0.0.0", "127.0.0.1");
    let mut stream =
        std::net::TcpStream::connect(&addr).with_context(|| format!("cannot connect to {addr}"))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    if answer.starts_with("HTTP/1.1 200") || answer.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        anyhow::bail!("unhealthy: {}", answer.lines().next().unwrap_or(""))
    }
}

fn print_key(name: &str, key: &str) {
    println!("API key for '{name}':\n\n    {key}\n");
    println!("Store it on the device now. It is not saved anywhere and cannot be shown again.");
}
