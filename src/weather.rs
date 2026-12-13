//! Outside weather near the storage unit, for comparison in the charts.
//!
//! Every hour the server asks Open-Meteo (https://open-meteo.com) for the
//! temperature and humidity at the unit's location, using the KNMI weather
//! model, and stores the hours that have passed. Open-Meteo is free for
//! non-commercial use and needs no key. Its data is licensed CC BY 4.0, so the
//! history page names the source.
//!
//! The location is set with THM_WEATHER_LAT and THM_WEATHER_LON (for example
//! in the `.env` file next to `compose.yaml`), so it is not in the public
//! repository. Without them this feature is simply off.

use anyhow::Context;
use serde::Deserialize;
use sqlx::SqlitePool;
use std::time::Duration;

/// Where the unit is, in decimal degrees.
#[derive(Debug, Clone, Copy)]
pub struct Location {
    pub lat: f64,
    pub lon: f64,
}

/// One hour of outside weather.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OutsideReading {
    pub at: i64,
    pub temp_c: f64,
    pub rh: f64,
}

/// The part of Open-Meteo's answer we use.
#[derive(Deserialize)]
struct Answer {
    hourly: Hourly,
}

#[derive(Deserialize)]
struct Hourly {
    time: Vec<i64>,
    temperature_2m: Vec<Option<f64>>,
    relative_humidity_2m: Vec<Option<f64>>,
}

/// The address to ask. `past_days` (0 to 92) fills in earlier hours.
pub fn url(loc: Location, past_days: u32) -> String {
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.2}&longitude={:.2}\
         &hourly=temperature_2m,relative_humidity_2m&models=knmi_seamless\
         &past_days={}&forecast_days=1&timeformat=unixtime&timezone=GMT",
        loc.lat,
        loc.lon,
        past_days.min(92)
    )
}

/// Turns Open-Meteo's JSON into readings, keeping only hours up to `now`
/// (the answer also contains a forecast, which we do not want).
pub fn parse(json: &str, now: i64) -> anyhow::Result<Vec<OutsideReading>> {
    let a: Answer = serde_json::from_str(json).context("unexpected answer from Open-Meteo")?;
    let h = a.hourly;
    Ok(h.time
        .iter()
        .zip(h.temperature_2m.iter().zip(h.relative_humidity_2m.iter()))
        .filter_map(|(&at, (&t, &rh))| match (t, rh) {
            (Some(temp_c), Some(rh)) if at <= now => Some(OutsideReading { at, temp_c, rh }),
            _ => None,
        })
        .collect())
}

/// Saves readings; an hour that is already there is updated (Open-Meteo
/// sometimes corrects the last hours a little).
pub async fn store(db: &SqlitePool, rows: &[OutsideReading]) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    for r in rows {
        sqlx::query(
            "INSERT INTO outside_readings (at, temp_c, rh) VALUES (?, ?, ?)
             ON CONFLICT (at) DO UPDATE SET temp_c = excluded.temp_c, rh = excluded.rh",
        )
        .bind(r.at)
        .bind(r.temp_c)
        .bind(r.rh)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Outside readings between `from` and `to`, oldest first.
pub async fn between(db: &SqlitePool, from: i64, to: i64) -> anyhow::Result<Vec<OutsideReading>> {
    Ok(sqlx::query_as::<_, OutsideReading>(
        "SELECT at, temp_c, rh FROM outside_readings WHERE at BETWEEN ? AND ? ORDER BY at",
    )
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?)
}

/// The newest outside reading.
pub async fn latest(db: &SqlitePool) -> anyhow::Result<Option<OutsideReading>> {
    Ok(sqlx::query_as::<_, OutsideReading>(
        "SELECT at, temp_c, rh FROM outside_readings ORDER BY at DESC LIMIT 1",
    )
    .fetch_optional(db)
    .await?)
}

/// Reads the location from THM_WEATHER_LAT / THM_WEATHER_LON, if both are set.
pub fn location_from_env() -> Option<Location> {
    let get = |name| std::env::var(name).ok()?.trim().parse::<f64>().ok();
    let (lat, lon) = (get("THM_WEATHER_LAT")?, get("THM_WEATHER_LON")?);
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon))
        .then_some(Location { lat, lon })
}

/// Runs forever in the background: fetch now (with the last 92 days the
/// first time), then every hour. After an error (for example no internet yet
/// right after the Pi starts) it tries again after 5 minutes.
pub async fn run(db: SqlitePool, loc: Location) {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("storage-monitor")
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            tracing::error!("weather: cannot create HTTP client: {err}");
            return;
        }
    };
    let mut past_days = 92;
    loop {
        let wait = match fetch_once(&client, &db, loc, past_days).await {
            Ok(n) => {
                tracing::info!(hours = n, "weather: outside readings updated");
                past_days = 1;
                3600
            }
            Err(err) => {
                tracing::warn!("weather: {err:#}");
                300
            }
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

async fn fetch_once(
    client: &reqwest::Client,
    db: &SqlitePool,
    loc: Location,
    past_days: u32,
) -> anyhow::Result<usize> {
    let body = client
        .get(url(loc, past_days))
        .send()
        .await
        .context("Open-Meteo not reachable")?
        .error_for_status()?
        .text()
        .await?;
    let rows = parse(&body, crate::devices::now())?;
    store(db, &rows).await?;
    Ok(rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_meteo_and_drops_the_forecast() {
        let json = r#"{"latitude":51.98,"longitude":6.56,
            "hourly_units":{"time":"unixtime","temperature_2m":"°C","relative_humidity_2m":"%"},
            "hourly":{"time":[1000,4600,8200],
                      "temperature_2m":[3.1,null,2.5],
                      "relative_humidity_2m":[91,90,93]}}"#;
        let rows = parse(json, 5000).unwrap();
        // 4600 has no temperature; 8200 is in the future.
        assert_eq!(
            rows,
            vec![OutsideReading {
                at: 1000,
                temp_c: 3.1,
                rh: 91.0
            }]
        );
        assert!(parse("{}", 0).is_err());
    }

    #[test]
    fn url_rounds_location_and_limits_days() {
        let u = url(
            Location {
                lat: 51.98671,
                lon: 6.56442,
            },
            500,
        );
        assert!(u.contains("latitude=51.99&longitude=6.56"));
        assert!(u.contains("past_days=92"));
        assert!(u.contains("models=knmi_seamless"));
    }
}
