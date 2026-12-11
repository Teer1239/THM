//! The `storage-monitor` program: runs the web server and has admin commands.
//!
//! Examples:
//!   storage-monitor serve
//!   storage-monitor device add opslag-1
//!   storage-monitor device list

use anyhow::Context;
use clap::{Parser, Subcommand};
use storage_monitor::{AppState, api, db, devices};

/// `clap` turns this struct into a command-line parser, including `--help`.
#[derive(Parser)]
#[command(version, about = "Temperature and humidity monitor for a storage unit")]
struct Cli {
    /// Path to the SQLite database file.
    #[arg(
        long,
        env = "THM_DB",
        default_value = "storage-monitor.db",
        global = true
    )]
    db: String,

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
    let pool = db::connect(&cli.db).await?;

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

fn print_key(name: &str, key: &str) {
    println!("API key for '{name}':\n\n    {key}\n");
    println!("Store it on the device now. It is not saved anywhere and cannot be shown again.");
}
