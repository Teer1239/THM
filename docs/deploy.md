# Setting up the Pi

Step by step, from a fresh Raspberry Pi 4 to a working monitor with Telegram
alerts and nightly backups. Commands run on the Pi (over SSH) unless noted.

## 1. Base system

1. Flash **Raspberry Pi OS Lite (64-bit)** with Raspberry Pi Imager. In the
   imager settings, turn on SSH and set your user name and password.
2. Log in and update: `sudo apt update && sudo apt full-upgrade -y`, then
   `sudo reboot`.
3. Turn on automatic security updates:
   `sudo apt install -y unattended-upgrades`.

## 2. Docker and Tailscale

```
curl -fsSL https://get.docker.com | sh
sudo usermod -aG docker $USER          # log out and in again afterwards
curl -fsSL https://tailscale.com/install.sh | sh
sudo tailscale up
```

In the Tailscale admin console, allow Funnel for this machine (Access
controls, `funnel` attribute) if Tailscale asks for it in step 6.

## 3. USB stick for backups

The app writes an encrypted copy of the database to the stick every night at
03:00 and keeps the last 14. The stick is only for backups, so formatting it
is fine. **This erases the stick.** Find its name first with `lsblk` (usually
`sda`, check the size):

```
sudo mkfs.ext4 -L thm-backup /dev/sda1
sudo mkdir -p /mnt/thm-backup
echo 'LABEL=thm-backup /mnt/thm-backup ext4 defaults,nofail,noatime 0 2' | sudo tee -a /etc/fstab
sudo mount /mnt/thm-backup
sudo touch /mnt/thm-backup/.thm-backup        # marks "this is the stick"
sudo chown -R 10001:10001 /mnt/thm-backup     # the app's user in the container
```

`nofail` lets the Pi start without the stick. The `.thm-backup` file is how
the app knows the stick is really there: without it, the app does not write
to the SD card by mistake but sends admins a Telegram message
("USB-stick niet gevonden") instead. If the stick was out and you plug it
back in, run `sudo mount /mnt/thm-backup` and `docker compose restart` so the
app sees it again.

## 4. Get the app and set the private settings

```
git clone https://github.com/Teer1239/THM.git && cd THM
cp .env.example .env
nano .env
```

Fill in `.env` (it is never committed, so it stays private):

| Setting | Value |
| --- | --- |
| `THM_WEATHER_LAT`, `THM_WEATHER_LON` | Location of the unit, two decimals |
| `THM_TELEGRAM_TOKEN` | Token from @BotFather (see step 7) |
| `THM_BACKUP_PATH` | `/mnt/thm-backup` |

Then `chmod 600 .env`.

## 5. Start

```
docker compose pull                   # ready image from GitHub, ~1 min
docker compose up -d
docker compose ps                     # "healthy" after ~10 s
docker compose exec -it app storage-monitor create-admin
docker compose exec app storage-monitor device add opslag-1   # copy the key for the sensor
docker compose exec app storage-monitor backup                # test the stick now
```

**Save the secrets once** (without `db.key` neither the database nor the
backups can be opened):

```
docker compose cp app:/data/secrets ./thm-secrets
```

Put the two files in a password manager, then `rm -r thm-secrets`. Do not
keep them on the backup stick: the stick alone must reveal nothing.

## 6. Public address

```
sudo tailscale funnel --bg 8080
tailscale funnel status               # shows https://<pi-name>.<tailnet>.ts.net
```

That address is for the website and for the sensor. Everyone must log in;
the sensor uses its own key.

## 7. Telegram

1. In Telegram, open **@BotFather**, send `/newbot`, pick a name. Copy the token
   into `.env` as `THM_TELEGRAM_TOKEN` and run `docker compose up -d`.
2. Each user logs in on the website, opens "Telegram", taps "Koppelcode maken"
   and then "Open de bot in Telegram".

Admins also get messages about the Pi itself: SD card almost full, Pi too
hot, backup failed or missing stick, stick almost full.

## Building on the Pi instead

The image is built on GitHub for every change, so the Pi only downloads it.
To compile on the Pi itself (15 to 30 minutes, needs about 8 GB free), use
`docker compose up -d --build` instead of `pull`.

## Updating

```
cd THM && git pull && docker compose pull && docker compose up -d
```

The database, keys and settings are kept.

## Restoring a backup

Backups are named `thm-YYYY-MM-DD.db` and are encrypted with the same
`db.key`. To go back to one (replace the date):

```
docker compose stop
docker compose run --rm --no-deps app restore /backup/thm-2026-12-13.db
docker compose start
```

The `restore` command first checks that the file opens with your key, so a
wrong file is refused before anything is overwritten.

On a **new Pi**, first do steps 1 to 4, run `docker compose up -d` once (this
creates new keys), stop it, and put your saved keys back before restoring:

```
docker compose stop
sudo chown -R 10001:10001 thm-secrets && sudo chmod 600 thm-secrets/*
docker compose run --rm --no-deps -v "$PWD/thm-secrets:/restore:ro" --entrypoint cp app \
  /restore/db.key /restore/session.key /data/secrets/
```

Then run the restore commands above.

## What runs by itself

| When | What |
| --- | --- |
| Every 15 min (sensor) | Readings arrive; the alert check runs every minute |
| Every hour | Outside weather is fetched |
| 03:00 | Backup to the stick, delete expired logins, readings older than 1 year become hourly averages |
| Monday 09:00 | Weekly summary in Telegram |
