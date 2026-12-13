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
use storage_monitor::{AppState, auth, db, devices, secrets};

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
    /// Create the first admin account (asks for name and password).
    CreateAdmin,
    /// Manage website users from the Pi (normally done on the website).
    #[command(subcommand)]
    User(UserCommand),
    /// Manage sensor devices and their API keys.
    #[command(subcommand)]
    Device(DeviceCommand),
    /// Make a backup to the USB stick now (normally done every night at 03:00).
    Backup,
    /// Put a backup back as the database. Stop the app first (see docs/deploy.md).
    Restore {
        /// The backup file, e.g. /backup/thm-2026-12-13.db
        file: PathBuf,
    },
    /// Check that the server answers (used by the container's health check).
    Healthcheck {
        #[arg(long, env = "THM_LISTEN", default_value = "127.0.0.1:8080")]
        listen: String,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    /// List all users.
    List,
    /// Give a user a new temporary password (for when the admin is locked out).
    ResetPassword { username: String },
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
    /// Set how many minutes the device waits between uploads (1 to 1440).
    /// The device picks it up with its next upload.
    SetInterval { name: String, minutes: i64 },
    /// Set how many minutes the device waits between measurements (1 to 1440).
    /// The device picks it up with its next upload.
    SetMeasure { name: String, minutes: i64 },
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
    if let Command::Restore { file } = &cli.command {
        storage_monitor::maintenance::restore(file, &db_path, &secrets.db_key).await?;
        println!("Back-up teruggezet. Start de app weer: docker compose start");
        return Ok(());
    }
    let pool = db::connect(&db_path.to_string_lossy(), &secrets.db_key).await?;

    // Folder on the USB stick for the nightly backups (see docs/deploy.md).
    let backup_dir = std::env::var("THM_BACKUP_DIR")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .map(std::path::PathBuf::from);

    match cli.command {
        Command::Backup => {
            let dir = backup_dir.context("set THM_BACKUP_DIR to the backup folder first")?;
            let now = devices::now();
            let path = storage_monitor::maintenance::backup(&pool, &dir, now).await?;
            // A manual backup that works also ends a "backup failed" alert.
            storage_monitor::notify::set_state(&pool, "backup_ok_at", &now.to_string()).await?;
            storage_monitor::notify::set_state(&pool, "backup_error", "").await?;
            println!("Backup written to {}", path.display());
        }
        Command::Serve { listen } => {
            // Nightly backup and clean-up at 03:00.
            match &backup_dir {
                Some(dir) => tracing::info!("nightly backup to {}", dir.display()),
                None => tracing::warn!("no backups: THM_BACKUP_DIR is not set"),
            }
            tokio::spawn(storage_monitor::maintenance::run(
                pool.clone(),
                backup_dir.clone(),
            ));
            // Outside weather, if a location is configured (see src/weather.rs).
            match storage_monitor::weather::location_from_env() {
                Some(loc) => {
                    tokio::spawn(storage_monitor::weather::run(pool.clone(), loc));
                }
                None => tracing::info!(
                    "outside weather off (set THM_WEATHER_LAT and THM_WEATHER_LON to turn it on)"
                ),
            }
            // Telegram bot, if a token is configured (see src/telegram.rs).
            match std::env::var("THM_TELEGRAM_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
            {
                Some(token) => {
                    let api = std::env::var("THM_TELEGRAM_API")
                        .unwrap_or_else(|_| "https://api.telegram.org".into());
                    let bot = storage_monitor::telegram::Bot::new(&api, token.trim())?;
                    tokio::spawn(storage_monitor::telegram::run(
                        pool.clone(),
                        bot,
                        cli.data_dir.clone(),
                        backup_dir.clone(),
                    ));
                }
                None => tracing::info!("Telegram off (set THM_TELEGRAM_TOKEN to turn it on)"),
            }
            let app = storage_monitor::app(AppState::new(pool.clone(), &secrets.session_key))
                .layer(tower_http::trace::TraceLayer::new_for_http());
            let listener = tokio::net::TcpListener::bind(&listen)
                .await
                .with_context(|| format!("could not listen on {listen}"))?;
            tracing::info!("listening on http://{listen}");
            // `with_connect_info` lets handlers see the visitor's address.
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await?;
            // Write everything into the main database file before stopping,
            // so the file on disk is complete on its own.
            let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&pool)
                .await;
            pool.close().await;
            tracing::info!("stopped cleanly");
        }
        Command::Restore { .. } => unreachable!("handled above"),
        Command::Healthcheck { .. } => unreachable!("handled above"),
        Command::CreateAdmin => create_admin(&pool).await?,
        Command::User(UserCommand::List) => {
            for u in auth::list_users(&pool).await? {
                let status = if u.disabled {
                    "uitgeschakeld"
                } else {
                    "actief"
                };
                println!(
                    "{:<20} {:<24} {:<10} {status}",
                    u.username,
                    u.display_name,
                    u.role().label()
                );
            }
        }
        Command::User(UserCommand::ResetPassword { username }) => {
            let user = auth::find_user(&pool, &username)
                .await?
                .with_context(|| format!("no user named '{username}'"))?;
            let password = auth::generate_temp_password();
            auth::set_password(&pool, user.id, &password, true).await?;
            auth::audit(
                &pool,
                Some("(Pi)"),
                "Wachtwoord gereset",
                &user.username,
                None,
            )
            .await?;
            println!(
                "Temporary password for '{}':\n\n    {password}\n",
                user.username
            );
            println!("They must choose a new password at the next login.");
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
            DeviceCommand::SetInterval { name, minutes } => {
                let device = devices::find_by_name(&pool, &name)
                    .await?
                    .with_context(|| format!("no device named '{name}'"))?;
                devices::set_interval(&pool, device.id, minutes.saturating_mul(60)).await?;
                auth::audit(
                    &pool,
                    Some("(Pi)"),
                    "Uploadinterval gewijzigd",
                    &format!("{name}: {minutes} min"),
                    None,
                )
                .await?;
                println!(
                    "Device '{name}' will upload every {minutes} minutes from its next upload."
                );
            }
            DeviceCommand::SetMeasure { name, minutes } => {
                let device = devices::find_by_name(&pool, &name)
                    .await?
                    .with_context(|| format!("no device named '{name}'"))?;
                devices::set_measure(&pool, device.id, minutes.saturating_mul(60)).await?;
                auth::audit(
                    &pool,
                    Some("(Pi)"),
                    "Meetinterval gewijzigd",
                    &format!("{name}: {minutes} min"),
                    None,
                )
                .await?;
                println!(
                    "Device '{name}' will measure every {minutes} minutes from its next upload."
                );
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
                    println!(
                        "{:<20} {:<8} measure {:>4} min  upload {:>4} min  fw {:<10} last seen: {seen}",
                        d.name,
                        status,
                        d.measure_s / 60,
                        d.interval_s / 60,
                        d.fw.as_deref().unwrap_or("-"),
                    );
                }
            }
        },
    }
    Ok(())
}

/// Asks for a user name and password in the terminal and creates an admin.
/// Only works while there is no active admin yet: after that, admins create
/// accounts on the website.
async fn create_admin(pool: &sqlx::SqlitePool) -> anyhow::Result<()> {
    use std::io::Write;
    if auth::active_admin_count(pool).await? > 0 {
        anyhow::bail!(
            "there is already an admin. Create users on the website, or use \
             `user reset-password <name>` if you are locked out"
        );
    }
    print!("Gebruikersnaam: ");
    std::io::stdout().flush()?;
    let mut username = String::new();
    std::io::stdin().read_line(&mut username)?;
    let username = username.trim().to_string();
    if let Err(msg) = auth::validate_username(&username) {
        anyhow::bail!(msg);
    }
    print!("Naam (zoals getoond op de site, Enter = gebruikersnaam): ");
    std::io::stdout().flush()?;
    let mut display_name = String::new();
    std::io::stdin().read_line(&mut display_name)?;

    // rpassword reads without showing what you type.
    let password = rpassword::prompt_password("Wachtwoord (minstens 12 tekens): ")?;
    if let Err(msg) = auth::validate_new_password(&password, &username) {
        anyhow::bail!(msg);
    }
    if rpassword::prompt_password("Wachtwoord herhalen: ")? != password {
        anyhow::bail!("de wachtwoorden zijn niet gelijk");
    }
    auth::create_user(
        pool,
        &username,
        display_name.trim(),
        auth::Role::Admin,
        &password,
        false,
    )
    .await?;
    auth::audit(
        pool,
        Some("(Pi)"),
        "Gebruiker aangemaakt",
        &format!("{username} (Beheerder)"),
        None,
    )
    .await?;
    println!("Beheerder '{username}' aangemaakt. Je kunt nu inloggen op de website.");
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

/// Waits for Ctrl+C or for `docker compose stop` (SIGTERM).
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("can listen for SIGTERM");
    tokio::select! {
        _ = ctrl_c => {}
        _ = term.recv() => {}
    }
    tracing::info!("stopping");
}
