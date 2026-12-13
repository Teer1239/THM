//! The alert checker: looks at the latest readings every minute and decides
//! which Telegram messages to send. Also makes the weekly summary, the Pi
//! health messages and the answer to "/status".
//!
//! Each problem (for example "vochtig" for sensor opslag-1) has a state in the
//! `alert_state` table. That gives the behaviour from the spec:
//! - an alert is sent when a problem starts,
//! - repeated at most every 6 hours while it lasts,
//! - and followed by an "alles weer normaal" message when it ends.

use crate::{
    climate::{MOULD_COLD_C, MOULD_RH_HIGH, MouldRisk},
    devices::{self, Device},
    limits::{self, Limits},
    notify::{self, Note},
    readings, weather,
    web::{dashboard::ago, dashboard::nl1, local_time},
};
use chrono::{Datelike, TimeZone, Timelike};
use chrono_tz::Europe::Amsterdam;
use sqlx::SqlitePool;
use std::path::Path;

/// How often an ongoing problem is repeated.
pub const REPEAT_SECS: i64 = 6 * 3600;
/// Readings older than this are too old to judge temperature or humidity;
/// the "geen verbinding" alert covers that case. Devices that upload less
/// often get a longer window (see `device_checks`).
const FRESH_SECS: i64 = 2 * 3600;
/// Below this battery voltage the admins get a "batterij bijna leeg" message.
/// A Li-ion 18650 cell is roughly 15 % full at 3.5 V.
pub const LOW_BATTERY_V: f64 = 3.5;
/// The battery counts as fine again from this voltage. The gap stops the
/// message from flapping on and off around the limit.
pub const BATTERY_OK_V: f64 = 3.7;

/// What happened to a problem since the last check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Nothing,
    Started,
    StillThere,
    Ended,
}

/// Updates the stored state of one problem and says what changed.
/// `present` is `None` when there is not enough data to tell; then nothing changes.
pub async fn update_state(
    db: &SqlitePool,
    device_id: i64,
    kind: &str,
    present: Option<bool>,
    now: i64,
) -> anyhow::Result<Change> {
    let Some(present) = present else {
        return Ok(Change::Nothing);
    };
    let row: Option<(bool, Option<i64>)> = sqlx::query_as(
        "SELECT active, last_sent_at FROM alert_state WHERE device_id = ? AND kind = ?",
    )
    .bind(device_id)
    .bind(kind)
    .fetch_optional(db)
    .await?;
    let (active, last_sent) = row.unwrap_or((false, None));
    let change = match (active, present) {
        (false, true) => Change::Started,
        (true, true) if last_sent.is_none_or(|t| now - t >= REPEAT_SECS) => Change::StillThere,
        (true, false) => Change::Ended,
        _ => Change::Nothing,
    };
    match change {
        Change::Started => {
            sqlx::query(
                "INSERT INTO alert_state (device_id, kind, active, since, last_sent_at)
                 VALUES (?, ?, 1, ?, ?)
                 ON CONFLICT (device_id, kind) DO UPDATE
                 SET active = 1, since = excluded.since, last_sent_at = excluded.last_sent_at",
            )
            .bind(device_id)
            .bind(kind)
            .bind(now)
            .bind(now)
            .execute(db)
            .await?;
        }
        Change::StillThere => {
            sqlx::query("UPDATE alert_state SET last_sent_at = ? WHERE device_id = ? AND kind = ?")
                .bind(now)
                .bind(device_id)
                .bind(kind)
                .execute(db)
                .await?;
        }
        Change::Ended => {
            sqlx::query("UPDATE alert_state SET active = 0 WHERE device_id = ? AND kind = ?")
                .bind(device_id)
                .bind(kind)
                .execute(db)
                .await?;
        }
        Change::Nothing => {}
    }
    Ok(change)
}

/// When the current run of readings matching `condition` (an SQL expression
/// on `temp_c` and `rh`) started, if the newest reading matches it.
async fn streak_start(
    db: &SqlitePool,
    device_id: i64,
    condition: &str,
) -> anyhow::Result<Option<i64>> {
    // The first matching reading after the last reading that did not match.
    let sql = format!(
        "SELECT MIN(measured_at) FROM readings
         WHERE device_id = ?1 AND measured_at > COALESCE(
             (SELECT MAX(measured_at) FROM readings WHERE device_id = ?1 AND NOT ({condition})),
             -1)"
    );
    Ok(sqlx::query_scalar(&sql)
        .bind(device_id)
        .fetch_one(db)
        .await?)
}

/// One problem to check for a device.
struct Check {
    kind: &'static str,
    urgent: bool,
    present: Option<bool>,
    start: String,
    end: String,
}

/// All checks for one sensor.
async fn device_checks(
    db: &SqlitePool,
    d: &Device,
    lim: &Limits,
    now: i64,
) -> anyhow::Result<Vec<Check>> {
    let name = &d.name;
    let latest = readings::latest(db, d.id).await?;
    let silent_after = lim.no_data_secs(d.interval_s);
    let fresh = latest
        .as_ref()
        .filter(|r| now - r.measured_at <= FRESH_SECS.max(silent_after));
    let mut checks = Vec::new();

    // No contact for an hour (or two missed uploads, whichever is longer).
    // Not urgent: often just the mobile network.
    checks.push(Check {
        kind: "verbinding",
        urgent: false,
        present: d.last_seen_at.map(|t| now - t > silent_after),
        start: format!(
            "⚠️ Geen verbinding met de sensor in {name} sinds {}.",
            d.last_seen_at.map(local_time).unwrap_or_default()
        ),
        end: format!("✅ De sensor in {name} is weer verbonden."),
    });

    let (t, rh) = fresh
        .map(|r| (nl1(r.temp_c), format!("{:.0}", r.rh)))
        .unwrap_or_default();
    checks.push(Check {
        kind: "vorst",
        urgent: true,
        present: fresh.map(|r| r.temp_c < lim.temp_min_c),
        start: format!(
            "🥶 Te koud in {name}: het is {t} °C, onder de grens van {} °C.{}",
            nl1(lim.temp_min_c),
            if fresh.is_some_and(|r| r.temp_c < 2.0) {
                " Spullen die niet tegen vorst kunnen, lopen gevaar."
            } else {
                ""
            }
        ),
        end: format!(
            "✅ In {name} is het weer boven de {} °C (nu {t} °C).",
            nl1(lim.temp_min_c)
        ),
    });
    checks.push(Check {
        kind: "warm",
        urgent: true,
        present: fresh.map(|r| r.temp_c > lim.temp_max_c),
        start: format!("🔥 Te warm in {name}: het is {t} °C."),
        end: format!(
            "✅ In {name} is het weer onder de {} °C (nu {t} °C).",
            nl1(lim.temp_max_c)
        ),
    });

    // Too humid for 6 hours in a row.
    let humid_since = if fresh.is_some() {
        streak_start(db, d.id, &format!("rh >= {}", lim.humid_rh)).await?
    } else {
        None
    };
    checks.push(Check {
        kind: "vochtig",
        urgent: true,
        present: fresh.map(|_| {
            humid_since.is_some_and(|s| now - s >= lim.humid_hours * 3600)
        }),
        start: format!(
            "💧 Te vochtig in {name}: al {} uur {} % of meer (nu {rh} %). Kijk of er een lek is of de deur openstaat.",
            lim.humid_hours,
            lim.humid_rh.round()
        ),
        end: format!("✅ De luchtvochtigheid in {name} is weer normaal (nu {rh} %)."),
    });

    // Mould risk "Hoog" for 3 days in a row.
    let mould_since = if fresh.is_some() {
        streak_start(
            db,
            d.id,
            &format!("rh >= {MOULD_RH_HIGH} AND temp_c >= {MOULD_COLD_C}"),
        )
        .await?
    } else {
        None
    };
    checks.push(Check {
        kind: "schimmel",
        urgent: false,
        present: fresh.map(|_| {
            mould_since.is_some_and(|s| now - s >= lim.mould_days * 86_400)
        }),
        start: format!(
            "🍄 Kans op schimmel in {name}: de lucht is al {} erg vochtig (nu {rh} %). Lucht de ruimte of zet er een ontvochtiger neer.",
            if lim.mould_days == 1 { "een dag".to_string() } else { format!("{} dagen", lim.mould_days) }
        ),
        end: format!("✅ De kans op schimmel in {name} is weer laag of verhoogd, niet meer hoog."),
    });
    Ok(checks)
}

/// The battery check. Only admins get it: battery voltage is a technical
/// detail, and they are the ones who charge or swap the battery.
fn battery_check(d: &Device) -> Check {
    let name = &d.name;
    let v = d.battery_v.unwrap_or_default();
    Check {
        kind: "batterij",
        urgent: false,
        // Between the two limits nothing changes, so it does not flap.
        present: d.battery_v.and_then(|v| {
            if v < LOW_BATTERY_V {
                Some(true)
            } else if v >= BATTERY_OK_V {
                Some(false)
            } else {
                None
            }
        }),
        start: format!(
            "🔋 De batterij van de sensor in {name} is bijna leeg ({}). Laad hem op of zet de stroom aan.",
            format!("{v:.2} V").replace('.', ",")
        ),
        end: format!("✅ De batterij van de sensor in {name} is weer opgeladen."),
    }
}

/// Turns state changes into messages.
async fn apply(
    db: &SqlitePool,
    device_id: i64,
    checks: Vec<Check>,
    users: &[i64],
    now: i64,
) -> anyhow::Result<Vec<Note>> {
    let mut notes = Vec::new();
    for c in checks {
        let text = match update_state(db, device_id, c.kind, c.present, now).await? {
            Change::Started => c.start,
            Change::StillThere => format!("Nog steeds: {}", c.start),
            Change::Ended => c.end,
            Change::Nothing => continue,
        };
        notes.extend(notify::to_all(users, &text, c.urgent));
    }
    Ok(notes)
}

/// Checks every active sensor. Returns the messages to send.
pub async fn check_devices(db: &SqlitePool, now: i64) -> anyhow::Result<Vec<Note>> {
    let users = notify::everyone(db).await?;
    let admins = notify::admins(db).await?;
    let lim = limits::load(db).await?;
    let mut notes = Vec::new();
    for d in devices::list(db).await? {
        if d.revoked_at.is_some() {
            continue;
        }
        let checks = device_checks(db, &d, &lim, now).await?;
        notes.extend(apply(db, d.id, checks, &users, now).await?);
        notes.extend(apply(db, d.id, vec![battery_check(&d)], &admins, now).await?);
    }
    Ok(notes)
}

// -------------------------------------------------------------- Pi health ---

/// Free space on the disk that holds `path`, as a fraction (0.0 to 1.0).
pub fn free_fraction(path: &Path) -> Option<f64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` only writes into the struct we pass; `c` is a valid
    // NUL-terminated path for the duration of the call.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 || s.f_blocks == 0 {
        return None;
    }
    Some(s.f_bavail as f64 / s.f_blocks as f64)
}

/// The Pi's processor temperature in °C, if the system shows it.
pub fn cpu_temp() -> Option<f64> {
    let raw = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp").ok()?;
    Some(raw.trim().parse::<f64>().ok()? / 1000.0)
}

/// Warn admins when the disk is almost full, the Pi runs hot, or the nightly
/// backup to the USB stick failed or the stick is (almost) full.
pub async fn check_pi(
    db: &SqlitePool,
    data_dir: &Path,
    backup_dir: Option<&Path>,
    now: i64,
) -> anyhow::Result<Vec<Note>> {
    let admins = notify::admins(db).await?;
    let free = free_fraction(data_dir);
    let temp = cpu_temp();
    let mut checks = vec![
        Check {
            kind: "pi_schijf",
            urgent: false,
            present: free.map(|f| f < 0.10),
            start: format!(
                "🖥️ De schijf van de Pi is bijna vol (nog {:.0} % vrij). Ruim oude bestanden op, anders stoppen de metingen.",
                free.unwrap_or(0.0) * 100.0
            ),
            end: "✅ De schijf van de Pi heeft weer genoeg ruimte.".into(),
        },
        Check {
            kind: "pi_warm",
            urgent: false,
            present: temp.map(|t| t > 80.0),
            start: format!(
                "🖥️ De Pi wordt erg warm ({:.0} °C). Zorg voor ventilatie.",
                temp.unwrap_or(0.0)
            ),
            end: "✅ De Pi is weer op een normale temperatuur.".into(),
        },
    ];
    if let Some(dir) = backup_dir {
        let error = notify::get_state(db, "backup_error")
            .await?
            .filter(|e| !e.is_empty());
        let ok_at: Option<i64> = notify::get_state(db, "backup_ok_at")
            .await?
            .and_then(|v| v.parse().ok());
        // Also warn when the last good backup is more than two nights old.
        let stale = ok_at.is_some_and(|t| now - t > 49 * 3600);
        checks.push(Check {
            kind: "pi_backup",
            urgent: false,
            present: Some(error.is_some() || stale),
            start: format!(
                "💾 De nachtelijke back-up naar de USB-stick is mislukt: {}",
                error.unwrap_or_else(|| "al twee nachten geen back-up gemaakt.".into())
            ),
            end: "✅ De back-up naar de USB-stick werkt weer.".into(),
        });
        let usb_free = dir
            .join(crate::maintenance::MARKER)
            .exists()
            .then(|| free_fraction(dir))
            .flatten();
        checks.push(Check {
            kind: "pi_usb_vol",
            urgent: false,
            present: usb_free.map(|f| f < 0.10),
            start: format!(
                "💾 De USB-stick voor de back-ups is bijna vol (nog {:.0} % vrij).",
                usb_free.unwrap_or(0.0) * 100.0
            ),
            end: "✅ De USB-stick heeft weer genoeg ruimte.".into(),
        });
    }
    apply(db, 0, checks, &admins, now).await
}

// --------------------------------------------------------- weekly summary ---

/// On Monday from 09:00 (Dutch time), once per week: last week's lowest,
/// highest and average values and the hours with high mould risk.
pub async fn weekly_summary(db: &SqlitePool, now: i64) -> anyhow::Result<Vec<Note>> {
    let Some(local) = Amsterdam.timestamp_opt(now, 0).single() else {
        return Ok(Vec::new());
    };
    if local.weekday() != chrono::Weekday::Mon || local.hour() < 9 {
        return Ok(Vec::new());
    }
    let week = format!(
        "{}-W{:02}",
        local.iso_week().year(),
        local.iso_week().week()
    );
    if notify::get_state(db, "summary_week").await?.as_deref() == Some(week.as_str()) {
        return Ok(Vec::new());
    }
    notify::set_state(db, "summary_week", &week).await?;
    let text = summary_text(db, now).await?;
    Ok(notify::to_all(&notify::everyone(db).await?, &text, false))
}

pub async fn summary_text(db: &SqlitePool, now: i64) -> anyhow::Result<String> {
    let from = now - 7 * 86_400;
    let mut text = String::from("📊 Weekoverzicht van de afgelopen 7 dagen");
    for d in devices::list(db).await? {
        if d.revoked_at.is_some() {
            continue;
        }
        let rows = readings::raw(db, d.id, from, now).await?;
        let Some((t, h)) = readings::summary(&rows) else {
            text.push_str(&format!("\n\n{}: geen metingen.", d.name));
            continue;
        };
        let mould_hours = rows
            .iter()
            .filter(|r| MouldRisk::from_reading(r.temp_c, r.rh) == MouldRisk::Hoog)
            .map(|r| r.measured_at / 3600)
            .collect::<std::collections::HashSet<_>>()
            .len();
        text.push_str(&format!(
            "\n\n{}\nTemperatuur: laagste {} °C, hoogste {} °C, gemiddeld {} °C\nLuchtvochtigheid: laagste {:.0} %, hoogste {:.0} %, gemiddeld {:.0} %\nUren met hoge kans op schimmel: {mould_hours}",
            d.name,
            nl1(t.min),
            nl1(t.max),
            nl1(t.avg),
            h.min,
            h.max,
            h.avg,
        ));
    }
    let outside = weather::between(db, from, now).await?;
    if !outside.is_empty() {
        let n = outside.len() as f64;
        let t = outside.iter().map(|o| o.temp_c).sum::<f64>() / n;
        let rh = outside.iter().map(|o| o.rh).sum::<f64>() / n;
        text.push_str(&format!("\n\nBuiten gemiddeld: {} °C en {rh:.0} %", nl1(t)));
    }
    Ok(text)
}

// ----------------------------------------------------------------- status ---

/// The answer to "/status".
pub async fn status_text(db: &SqlitePool, now: i64) -> anyhow::Result<String> {
    let mut parts = Vec::new();
    let lim = limits::load(db).await?;
    for d in devices::list(db).await? {
        if d.revoked_at.is_some() {
            continue;
        }
        let Some(r) = readings::latest(db, d.id).await? else {
            parts.push(format!("{}: nog geen metingen.", d.name));
            continue;
        };
        let risk = MouldRisk::from_reading(r.temp_c, r.rh);
        let (_, status) =
            crate::web::dashboard::status(Some(&r), d.last_seen_at, d.interval_s, &lim, now);
        parts.push(format!(
            "{}: {}\nTemperatuur {} °C, luchtvochtigheid {:.0} %\nKans op schimmel: {}\nLaatste meting: {} ({})",
            d.name,
            status,
            nl1(r.temp_c),
            r.rh,
            risk.label(),
            local_time(r.measured_at),
            ago(now - r.measured_at),
        ));
    }
    if parts.is_empty() {
        parts.push("Er is nog geen sensor gekoppeld.".into());
    }
    if let Some(o) = weather::latest(db).await?
        && now - o.at < 3 * 3600
    {
        parts.push(format!("Buiten: {} °C en {:.0} %", nl1(o.temp_c), o.rh));
    }
    Ok(parts.join("\n\n"))
}
