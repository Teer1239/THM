# THM: temperature and humidity monitor

Monitors temperature and humidity in a remote storage unit. A cellular
(NB-IoT / LTE-M) sensor uploads readings to a Rust server on a Raspberry Pi 4,
which will show them on a Dutch website and send alerts via Telegram.

Status: **milestone 1 of 5** (upload API, devices, fake sensor). Login, the
dashboard, Telegram and deployment follow. See the project spec for the plan.

## Run it locally

You need Rust (install from https://rustup.rs).

```
# 1. Add a device and copy the key it prints
cargo run -- device add opslag-1

# 2. Start the server (http://127.0.0.1:8080)
cargo run -- serve

# 3. In a second terminal: fill 7 days of fake history, then send every 10 s
cargo run --bin fake-sensor -- --key <KEY> --backfill-days 7 --interval 10
```

The database is `storage-monitor.db` in the current folder. Change it with
`--db <path>` or the `THM_DB` environment variable.

## Commands

| Command | What it does |
| --- | --- |
| `storage-monitor serve` | Run the web server (`--listen`, default `127.0.0.1:8080`) |
| `storage-monitor device add <name>` | Add a sensor and print its API key once |
| `storage-monitor device list` | Show sensors and when they last reported |
| `storage-monitor device rotate <name>` | New key; the old one stops working |
| `storage-monitor device revoke <name>` | Block a sensor |

## Project layout

| Path | Contents |
| --- | --- |
| `src/main.rs` | Command-line commands and starting the server |
| `src/api.rs` | Upload endpoint and its checks |
| `src/devices.rs` | Devices and API keys (only hashes are stored) |
| `src/db.rs` | Opening SQLite and running migrations |
| `src/rate_limit.rs` | Simple per-device upload limit |
| `src/bin/fake-sensor.rs` | Pretend sensor for testing |
| `migrations/` | Database tables (SQL) |
| `tests/` | Tests; run with `cargo test` |
| `docs/api.md` | The upload API contract for the microcontroller |

## Security notes

This repository is public. Never commit device keys, the Telegram bot token,
database files or config files with secrets; `.gitignore` already excludes
`*.db`, `.env` and `config.toml`.
