//! Dew point and mould risk, calculated from temperature and humidity.
//!
//! These are plain functions without a database, so they are easy to test and
//! can be used by the dashboard (milestone 4) and the Telegram alerts
//! (milestone 5) alike.

/// The dew point in °C: the temperature at which the air's moisture would
/// condense into water drops. Surfaces colder than this get wet.
///
/// Uses the Magnus formula (constants by Sonntag, 1990), which is accurate to
/// about 0.1 °C between -45 and 60 °C. Returns `None` for 0 % humidity, where
/// there is no dew point.
pub fn dew_point(temp_c: f64, rh: f64) -> Option<f64> {
    if !(rh > 0.0 && rh <= 100.0) {
        return None;
    }
    const A: f64 = 17.62;
    const B: f64 = 243.12;
    let gamma = (rh / 100.0).ln() + A * temp_c / (B + temp_c);
    Some(B * gamma / (A - gamma))
}

/// How likely mould is to grow with these conditions.
///
/// The order matters: `Laag < Verhoogd < Hoog`, so levels can be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MouldRisk {
    Laag,
    Verhoogd,
    Hoog,
}

// The limits below come from conservation research; see "Standaard
// drempels" in the spec for the sources.
//
// - Below 65 % mould cannot grow; growing mould dies back (Canadian
//   Conservation Institute).
// - At 75 % the fastest spores germinate in about 12 days, at 80 % in about
//   1.5 days and at 85 % in half a day (CCI, Table 1).
// - Cold slows growth a lot: in the Isaksson model, growth at 5 °C is about
//   three times slower than at 20 °C.

/// Humidity (%) from which the risk is "Verhoogd".
pub const MOULD_RH_RAISED: f64 = 65.0;
/// Humidity (%) from which the risk is "Hoog".
pub const MOULD_RH_HIGH: f64 = 75.0;
/// Below this temperature (°C) mould grows very slowly, so the level drops a step.
pub const MOULD_COLD_C: f64 = 5.0;

/// Default alert limits. Operators can change them on the "Drempels" page
/// once that exists (milestone 4); these are the starting values.
pub mod defaults {
    /// "Vochtig" alert: humidity at or above this (%) ...
    pub const HUMID_ALERT_RH: f64 = 80.0;
    /// ... for this many hours in a row.
    pub const HUMID_ALERT_HOURS: i64 = 6;
    /// "Schimmelrisico" alert: mould risk "Hoog" for this many hours in a row.
    pub const MOULD_ALERT_HOURS: i64 = 72;
    /// Frost alert below this temperature (°C).
    pub const TEMP_MIN_C: f64 = 2.0;
    /// Heat alert above this temperature (°C).
    pub const TEMP_MAX_C: f64 = 30.0;
    /// "Geen verbinding" alert after this many minutes without a reading.
    pub const NO_DATA_MINUTES: i64 = 60;
}

impl MouldRisk {
    /// The rule of thumb from the spec: humidity sets the level, and cold air
    /// lowers it by one step.
    pub fn from_reading(temp_c: f64, rh: f64) -> Self {
        let by_humidity = if rh >= MOULD_RH_HIGH {
            MouldRisk::Hoog
        } else if rh >= MOULD_RH_RAISED {
            MouldRisk::Verhoogd
        } else {
            MouldRisk::Laag
        };
        if temp_c < MOULD_COLD_C {
            by_humidity.one_lower()
        } else {
            by_humidity
        }
    }

    fn one_lower(self) -> Self {
        match self {
            MouldRisk::Hoog => MouldRisk::Verhoogd,
            MouldRisk::Verhoogd | MouldRisk::Laag => MouldRisk::Laag,
        }
    }

    /// Short Dutch word for the dashboard.
    pub fn label(self) -> &'static str {
        match self {
            MouldRisk::Laag => "Laag",
            MouldRisk::Verhoogd => "Verhoogd",
            MouldRisk::Hoog => "Hoog",
        }
    }

    /// One plain Dutch sentence for non-technical users.
    pub fn advice(self) -> &'static str {
        match self {
            MouldRisk::Laag => "De lucht is droog genoeg. Geen kans op schimmel.",
            MouldRisk::Verhoogd => "De lucht is vochtig. Houd het in de gaten.",
            MouldRisk::Hoog => {
                "De lucht is erg vochtig. Als dit lang duurt, kan er schimmel ontstaan."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dew_point_matches_known_values() {
        // At 100 % humidity the dew point equals the air temperature.
        assert!((dew_point(10.0, 100.0).unwrap() - 10.0).abs() < 0.01);
        // 20 °C and 50 % gives about 9.3 °C (standard table value).
        assert!((dew_point(20.0, 50.0).unwrap() - 9.3).abs() < 0.1);
        // 5 °C and 80 % gives about 1.9 °C.
        assert!((dew_point(5.0, 80.0).unwrap() - 1.9).abs() < 0.1);
        assert_eq!(dew_point(20.0, 0.0), None);
        assert_eq!(dew_point(20.0, f64::NAN), None);
    }

    #[test]
    fn mould_risk_follows_humidity() {
        assert_eq!(MouldRisk::from_reading(15.0, 64.9), MouldRisk::Laag);
        assert_eq!(MouldRisk::from_reading(15.0, 65.0), MouldRisk::Verhoogd);
        assert_eq!(MouldRisk::from_reading(15.0, 75.0), MouldRisk::Hoog);
    }

    #[test]
    fn cold_air_lowers_mould_risk() {
        assert_eq!(MouldRisk::from_reading(3.0, 85.0), MouldRisk::Verhoogd);
        assert_eq!(MouldRisk::from_reading(3.0, 70.0), MouldRisk::Laag);
        assert_eq!(MouldRisk::from_reading(3.0, 50.0), MouldRisk::Laag);
        assert!(MouldRisk::Hoog > MouldRisk::Verhoogd);
    }
}
