//! A pretend sensor for testing without hardware.
//!
//! It sends realistic-looking temperature and humidity values to the upload API,
//! exactly the way the real microcontroller will.
//!
//! Examples:
//!   # Fill the last 7 days with readings (15 minutes apart), then stop:
//!   fake-sensor --key <KEY> --backfill-days 7
//!
//!   # Send a "live" reading every 10 seconds until you press Ctrl+C:
//!   fake-sensor --key <KEY> --interval 10
//!
//!   # Behave like the real sensor: wait as long as the server says
//!   # (the interval set on the "Apparaten" page):
//!   fake-sensor --key <KEY> --live
//!
//!   # Pretend the humidity is too high (for testing alerts later):
//!   fake-sensor --key <KEY> --interval 10 --humid

use anyhow::{Context, bail};
use chrono::{DateTime, Duration, Utc};
use clap::Parser;
use rand::Rng;
use serde_json::json;

#[derive(Parser)]
#[command(about = "Sends fake sensor readings to the storage monitor")]
struct Args {
    /// Base address of the server.
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    url: String,
    /// The device API key from `storage-monitor device add`.
    #[arg(long, env = "THM_DEVICE_KEY")]
    key: String,
    /// Fill this many days of history first (one reading every 15 minutes).
    #[arg(long)]
    backfill_days: Option<u32>,
    /// Seconds between live readings. Overrides the interval the server sends.
    /// Without this or --live, the program stops after the backfill.
    #[arg(long)]
    interval: Option<u64>,
    /// Keep sending live readings, waiting as long as the server says.
    #[arg(long)]
    live: bool,
    /// Add 25 % to the humidity, to simulate a damp storage unit.
    #[arg(long)]
    humid: bool,
}

/// A made-up but plausible reading for moment `t`: colder at night,
/// a little noise, humidity moving opposite to temperature.
fn fake_reading(t: DateTime<Utc>, humid: bool) -> serde_json::Value {
    let mut rng = rand::rng();
    let day_phase = (t.timestamp() % 86_400) as f64 / 86_400.0 * std::f64::consts::TAU;
    let temp = 9.0 + 4.0 * (day_phase - 2.0).sin() + rng.random_range(-0.3..0.3);
    let mut rh = 62.0 - 6.0 * (day_phase - 2.0).sin() + rng.random_range(-1.0..1.0);
    if humid {
        rh += 25.0;
    }
    json!({
        "t": t.to_rfc3339(),
        "temp_c": (temp * 10.0).round() / 10.0,
        "rh": (rh.clamp(0.0, 100.0) * 10.0).round() / 10.0,
    })
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let live = args.live || args.interval.is_some();
    if args.backfill_days.is_none() && !live {
        bail!("give --backfill-days, --live, --interval, or a combination");
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let endpoint = format!("{}/api/v1/readings", args.url.trim_end_matches('/'));
    // The sequence number must go up with every upload. Starting from the
    // current time in milliseconds means a restart never reuses an old number.
    let mut seq = Utc::now().timestamp_millis();
    let mut rng = rand::rng();

    // Sends one upload and returns the interval (seconds) the server asks for.
    let mut send = |readings: Vec<serde_json::Value>| -> anyhow::Result<Option<u64>> {
        seq += 1;
        let body = json!({
            "seq": seq,
            "readings": readings,
            "battery_v": (rng.random_range(3.55..3.65_f64) * 100.0).round() / 100.0,
            "rssi_dbm": rng.random_range(-105..-85),
        });
        let resp = client
            .post(&endpoint)
            .bearer_auth(&args.key)
            .json(&body)
            .send()
            .with_context(|| format!("could not reach {endpoint}"))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            bail!("server answered {status}: {text}");
        }
        println!("{status} {text}");
        // The answer carries the device settings, like a real sensor would use.
        let interval = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["settings"]["interval_s"].as_u64());
        Ok(interval)
    };

    if let Some(days) = args.backfill_days {
        let now = Utc::now();
        let start = now - Duration::days(days.into());
        let times: Vec<_> = (0..)
            .map(|i| start + Duration::minutes(15 * i))
            .take_while(|t| *t <= now)
            .collect();
        println!("Backfilling {} readings...", times.len());
        // Send in batches of 96, like a device that was offline for a day.
        for chunk in times.chunks(96) {
            send(chunk.iter().map(|t| fake_reading(*t, args.humid)).collect())?;
        }
    }

    if live {
        match args.interval {
            Some(secs) => println!("Sending a reading every {secs} s. Press Ctrl+C to stop."),
            None => println!("Sending readings at the interval the server asks for. Ctrl+C stops."),
        }
        let mut current: Option<u64> = None;
        loop {
            let from_server = send(vec![fake_reading(Utc::now(), args.humid)])?;
            if let (None, Some(secs)) = (args.interval, from_server)
                && from_server != current
            {
                println!("Server asks for an upload every {} s.", secs);
                current = from_server;
            }
            // Fallback of 15 minutes if the server sent no interval.
            let secs = args.interval.or(current).unwrap_or(900);
            std::thread::sleep(std::time::Duration::from_secs(secs));
        }
    }
    Ok(())
}
