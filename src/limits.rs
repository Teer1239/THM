//! Alert limits that operators and admins can change on the website
//! ("Grenswaarden"). They are stored as one small JSON value in `app_state`.
//! Until someone saves them, the researched defaults from `climate::defaults`
//! apply.
//!
//! The mould-risk scale itself (Laag / Verhoogd / Hoog) is not adjustable:
//! it follows building-physics research, not personal taste.

use crate::{climate::defaults, notify};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

const KEY: &str = "limits";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// Below this temperature: frost alert (°C).
    pub temp_min_c: f64,
    /// Above this temperature: heat alert (°C).
    pub temp_max_c: f64,
    /// Humidity that counts as "too humid" (%).
    pub humid_rh: f64,
    /// How many hours in a row before "too humid" is sent.
    pub humid_hours: i64,
    /// How many days of mould risk "Hoog" before an alert is sent.
    pub mould_days: i64,
    /// Minutes without contact before "no connection" is sent.
    pub no_data_minutes: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            temp_min_c: defaults::TEMP_MIN_C,
            temp_max_c: defaults::TEMP_MAX_C,
            humid_rh: defaults::HUMID_ALERT_RH,
            humid_hours: defaults::HUMID_ALERT_HOURS,
            mould_days: defaults::MOULD_ALERT_HOURS / 24,
            no_data_minutes: defaults::NO_DATA_MINUTES,
        }
    }
}

/// Allowed ranges, also shown on the page. Wide enough for any storage unit,
/// narrow enough that a typo cannot switch an alert off by accident.
pub const TEMP_MIN_RANGE: (f64, f64) = (-10.0, 15.0);
pub const TEMP_MAX_RANGE: (f64, f64) = (15.0, 45.0);
pub const HUMID_RH_RANGE: (f64, f64) = (60.0, 95.0);
pub const HUMID_HOURS_RANGE: (i64, i64) = (1, 48);
pub const MOULD_DAYS_RANGE: (i64, i64) = (1, 14);
pub const NO_DATA_RANGE: (i64, i64) = (30, 1440);

impl Limits {
    /// Seconds without contact before a device counts as "geen verbinding".
    /// That is the limit set on the page, but never less than two missed
    /// uploads plus 5 minutes, so a device that uploads hourly is not
    /// reported every hour.
    pub fn no_data_secs(&self, interval_s: i64) -> i64 {
        (self.no_data_minutes * 60).max(2 * interval_s + 300)
    }

    /// Checks the values. The error is a plain Dutch sentence for the page.
    pub fn validate(&self) -> Result<(), &'static str> {
        let within = |v: f64, (lo, hi): (f64, f64)| v.is_finite() && v >= lo && v <= hi;
        let within_i = |v: i64, (lo, hi): (i64, i64)| v >= lo && v <= hi;
        if !within(self.temp_min_c, TEMP_MIN_RANGE) {
            return Err("De laagste temperatuur moet tussen -10 en 15 °C liggen.");
        }
        if !within(self.temp_max_c, TEMP_MAX_RANGE) {
            return Err("De hoogste temperatuur moet tussen 15 en 45 °C liggen.");
        }
        if self.temp_max_c - self.temp_min_c < 5.0 {
            return Err("De hoogste temperatuur moet minstens 5 °C boven de laagste liggen.");
        }
        if !within(self.humid_rh, HUMID_RH_RANGE) {
            return Err("De luchtvochtigheid moet tussen 60 en 95 % liggen.");
        }
        if !within_i(self.humid_hours, HUMID_HOURS_RANGE) {
            return Err("Het aantal uren vocht moet tussen 1 en 48 liggen.");
        }
        if !within_i(self.mould_days, MOULD_DAYS_RANGE) {
            return Err("Het aantal dagen schimmelkans moet tussen 1 en 14 liggen.");
        }
        if !within_i(self.no_data_minutes, NO_DATA_RANGE) {
            return Err("De tijd zonder verbinding moet tussen 30 en 1440 minuten liggen.");
        }
        Ok(())
    }
}

/// The current limits. Falls back to the defaults if nothing (valid) is saved.
pub async fn load(db: &SqlitePool) -> anyhow::Result<Limits> {
    let saved = notify::get_state(db, KEY).await?;
    Ok(saved
        .and_then(|s| serde_json::from_str::<Limits>(&s).ok())
        .filter(|l| l.validate().is_ok())
        .unwrap_or_default())
}

/// Saves new limits after checking them.
pub async fn save(db: &SqlitePool, limits: &Limits) -> anyhow::Result<()> {
    if let Err(msg) = limits.validate() {
        anyhow::bail!(msg);
    }
    notify::set_state(db, KEY, &serde_json::to_string(limits)?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        assert_eq!(Limits::default().validate(), Ok(()));
        assert_eq!(Limits::default().mould_days, 3);
    }

    #[test]
    fn bad_values_are_refused() {
        let ok = Limits::default();
        for bad in [
            Limits {
                temp_min_c: -20.0,
                ..ok
            },
            Limits {
                temp_max_c: 60.0,
                ..ok
            },
            Limits {
                temp_min_c: 14.0,
                temp_max_c: 16.0,
                ..ok
            },
            Limits {
                humid_rh: 99.0,
                ..ok
            },
            Limits {
                humid_rh: f64::NAN,
                ..ok
            },
            Limits {
                humid_hours: 0,
                ..ok
            },
            Limits {
                mould_days: 30,
                ..ok
            },
            Limits {
                no_data_minutes: 5,
                ..ok
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
