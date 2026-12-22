# THM: temperature and humidity monitor

Monitors temperature and humidity in a remote storage unit. A cellular
(LTE Cat-1, LilyGO T-A7670E) sensor uploads readings to a Rust server on a Raspberry Pi 4,
which shows them on a Dutch website and sends alerts via Telegram.

Status: **all 6 milestones built** (upload API, login and users, device health,
dashboard with outside weather, Telegram alerts, backups and deployment).
The sensor firmware comes next. Full Pi setup: [docs/deploy.md](docs/deploy.md).

## What the website does

Everyone logs in; there is no self sign-up. The admin creates all accounts.

| Page | Who | What |
| --- | --- | --- |
| Overzicht | everyone | Current temperature, humidity, dew point and mould risk, with a traffic light |
| Geschiedenis | everyone | Zoomable charts with the outside weather beside them, CSV download |
| Telegram | everyone | Link your Telegram, set quiet hours |
| Grenswaarden | operator, admin | When alerts are sent: temperature, humidity, how long, no contact |
| Apparaten | admin | Sensors, battery and signal, firmware version, measure and upload interval |
| Gebruikers, Logboek | admin | Accounts, password resets, audit log |

Roles: **Beheerder** (admin), **Operator** and **Kijker** (viewer). Viewers and
operators never see technical details like keys, voltages or error codes.
Operators can also change when alerts are sent (page "Grenswaarden").

## Run it on the Pi (Docker)

This is the short version. The full step-by-step guide, with the USB stick
for backups, Telegram and restoring, is [docs/deploy.md](docs/deploy.md).

You need Docker with the compose plugin on the Pi
(`curl -fsSL https://get.docker.com | sh`), and Tailscale.

```
git clone https://github.com/Teer1239/THM.git && cd THM
cp .env.example .env && nano .env     # location, Telegram token, backup folder
docker compose pull                   # ready image, built on GitHub
docker compose up -d
docker compose ps                     # should say "healthy" after ~10 s
docker compose exec -it app storage-monitor create-admin    # your own admin account
docker compose exec app storage-monitor device add opslag-1
sudo tailscale funnel --bg 8080       # public HTTPS address for the sensor and the site
```

On the first start the container creates, inside the `thm-data` volume:

| File | What it is |
| --- | --- |
| `storage-monitor.db` | The database, **encrypted** with SQLCipher (AES-256) |
| `secrets/db.key` | Random key that encrypts the database |
| `secrets/session.key` | Random key that will sign login cookies |

Nobody has to make up or type these keys. They stay the same across restarts
and updates (`docker compose pull && docker compose up -d` keeps the volume).

**Back up the secrets once, right after the first start.** Without `db.key`
the database cannot be opened, not even by you:

```
docker compose cp app:/data/secrets ./thm-secrets
```

Keep that folder somewhere safe and separate from the database backups (for
example in a password manager), then delete the local copy.

The app only listens on `127.0.0.1:8080` on the Pi. Tailscale Funnel is the
only way in from outside. The container runs as an unprivileged user, with a
read-only file system and no extra kernel capabilities.

## Backups

Every night at 03:00 the app writes an encrypted copy of the database to a
USB stick on the Pi and keeps the last 14. If a backup fails or the stick is
missing, admins get a Telegram message. Setting up the stick and restoring a
backup: see [docs/deploy.md](docs/deploy.md).

## Outside weather

The history charts can show the outside temperature and humidity near the
unit (from [Open-Meteo](https://open-meteo.com), KNMI model, free, no key).
Copy `.env.example` to `.env` next to `compose.yaml`, fill in the latitude
and longitude, and restart with `docker compose up -d`. `.env` is not
committed, so the location stays private. The Pi needs outgoing internet
access to `api.open-meteo.com`. The weather is fetched and shown whether or
not a sensor is sending readings.

## Telegram

1. In Telegram, open **@BotFather**, send `/newbot` and follow the steps.
   You get a token like `123456:ABC-...`.
2. Put it in `.env` next to `compose.yaml` as `THM_TELEGRAM_TOKEN=...` and
   restart with `docker compose up -d`. Never commit the token.
3. Each user opens "Telegram" on the website, taps "Koppelcode maken" and then
   "Open de bot in Telegram". That links their account.

Commands in the chat: `/status`, `/stil 2u` (or `/stil uit`), `/weekoverzicht`,
`/hulp`. Quiet hours (default 22:00-07:00) are set per user on the website;
urgent alerts (frost, heat, too humid) always go out at once.

## Run it locally (for development)

You need Rust (install from https://rustup.rs).

```
# 1. Create your admin account, add a device and copy the key it prints
cargo run -- create-admin
cargo run -- device add opslag-1

# 2. Start the server and log in at http://localhost:8080
cargo run -- serve

# 3. In a second terminal: fill 7 days of fake history, then send every 10 s
cargo run --bin fake-sensor -- --key <KEY> --backfill-days 7 --interval 10

# Or behave like the real sensor: wait as long as the server says. Change
# "Uploaden elke ... minuten" on the Apparaten page and watch it follow.
cargo run --bin fake-sensor -- --key <KEY> --live
```

The database and its keys go in a `data/` folder in the current folder
(created on first start). Change it with `--data-dir <path>` or the
`THM_DATA_DIR` environment variable.

## Commands

| Command | What it does |
| --- | --- |
| `storage-monitor serve` | Run the web server (`--listen`, default `127.0.0.1:8080`) |
| `storage-monitor create-admin` | Create the first admin (only while there is none) |
| `storage-monitor user list` | Show website users |
| `storage-monitor user reset-password <name>` | New temporary password, for when an admin is locked out |
| `storage-monitor device add <name>` | Add a sensor and print its API key once |
| `storage-monitor device list` | Show sensors and when they last reported |
| `storage-monitor device rotate <name>` | New key; the old one stops working |
| `storage-monitor device revoke <name>` | Block a sensor |
| `storage-monitor device set-interval <name> <minutes>` | Upload interval sent to the sensor (also on the Apparaten page) |
| `storage-monitor device set-measure <name> <minutes>` | Measure interval sent to the sensor (also on the Apparaten page) |
| `storage-monitor backup` | Back up to the USB stick now (normally every night at 03:00) |
| `storage-monitor restore <file>` | Put a backup back (stop the app first, see docs/deploy.md) |
| `storage-monitor healthcheck` | Exit 0 if the server answers (used by Docker) |

In Docker, put `docker compose exec app` in front of each command.

## Project layout

| Path | Contents |
| --- | --- |
| `src/main.rs` | Command-line commands and starting the server |
| `src/api.rs` | Upload endpoint and its checks |
| `src/devices.rs` | Devices, API keys (only hashes are stored), measure and upload interval, firmware version, battery/signal history |
| `src/climate.rs` | Dew point and mould risk calculation |
| `src/db.rs` | Opening the encrypted SQLite database and running migrations |
| `src/secrets.rs` | Generating and loading the secret keys |
| `src/rate_limit.rs` | Simple limits: uploads per device, failed logins |
| `src/auth.rs` | Users, roles, passwords (Argon2id), sessions, audit log |
| `src/lib.rs` | Puts the pieces together: routes and security headers |
| `src/web.rs` | The Dutch web pages and their checks (login, CSRF, admin only) |
| `src/web/devices_page.rs` | The admin page "Apparaten" |
| `src/web/telegram_page.rs` | The page "Telegram" (linking, quiet hours) |
| `src/web/limits_page.rs` | The page "Grenswaarden" |
| `src/web/dashboard.rs` | "Overzicht", "Geschiedenis" and the CSV download |
| `src/telegram.rs` | Telegram bot: commands, linking, sending |
| `src/alerts.rs` | Alert rules, weekly summary, Pi health, /status text |
| `src/notify.rs` | Linking codes, quiet hours, /stil, held-back messages |
| `src/weather.rs` | Fetches outside weather every hour (Open-Meteo) |
| `src/maintenance.rs` | Nightly jobs: USB backup, clean-up, keeping old readings as hourly averages |
| `src/limits.rs` | Adjustable alert limits (defaults are the researched values) |
| `src/readings.rs` | Reading measurements back for the pages (hourly averages for long periods) |
| `static/history.js` | Draws the history charts in the browser |
| `static/vendor/echarts/` | Apache ECharts chart library (Apache 2.0), served from the Pi itself |
| `templates/`, `static/` | HTML templates and the stylesheet |
| `src/bin/fake-sensor.rs` | Pretend sensor for testing |
| `migrations/` | Database tables (SQL) |
| `tests/` | Tests; run with `cargo test` |
| `docs/deploy.md` | Setting up the Pi, USB backups, restoring |
| `docs/api.md` | The upload API contract for the microcontroller |
| `Dockerfile`, `compose.yaml` | Container image and how it runs on the Pi |

## Security notes

This repository is public. Never commit device keys, the Telegram bot token,
database files or config files with secrets; `.gitignore` already excludes
`*.db`, `data/`, `.env` and `config.toml`.
