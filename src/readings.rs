//! Reading measurements back out of the database for the dashboard,
//! the history chart and the CSV export.

use sqlx::SqlitePool;

/// One measurement (or, for long periods, an hourly average).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Reading {
    /// Unix time in seconds (UTC).
    pub measured_at: i64,
    pub temp_c: f64,
    pub rh: f64,
}

/// Periods longer than this are shown as hourly averages, so a full year is
/// about 8,800 points instead of 35,000 and the chart stays fast on a phone.
pub const RAW_LIMIT_SECS: i64 = 35 * 24 * 3600;

/// The newest reading of a device, if it has any.
pub async fn latest(db: &SqlitePool, device_id: i64) -> anyhow::Result<Option<Reading>> {
    Ok(sqlx::query_as::<_, Reading>(
        "SELECT measured_at, temp_c, rh FROM readings
         WHERE device_id = ? ORDER BY measured_at DESC LIMIT 1",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await?)
}

/// Every reading between `from` and `to` (inclusive), oldest first.
pub async fn raw(
    db: &SqlitePool,
    device_id: i64,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<Reading>> {
    Ok(sqlx::query_as::<_, Reading>(
        "SELECT measured_at, temp_c, rh FROM readings
         WHERE device_id = ? AND measured_at BETWEEN ? AND ?
         ORDER BY measured_at",
    )
    .bind(device_id)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?)
}

/// Readings for the chart: raw for short periods, hourly averages for long ones.
pub async fn for_chart(
    db: &SqlitePool,
    device_id: i64,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<Reading>> {
    if to - from <= RAW_LIMIT_SECS {
        return raw(db, device_id, from, to).await;
    }
    // `measured_at / 3600 * 3600` rounds every time down to the whole hour;
    // GROUP BY then averages all readings within that hour.
    Ok(sqlx::query_as::<_, Reading>(
        "SELECT measured_at / 3600 * 3600 AS measured_at,
                AVG(temp_c) AS temp_c, AVG(rh) AS rh
         FROM readings
         WHERE device_id = ? AND measured_at BETWEEN ? AND ?
         GROUP BY measured_at / 3600
         ORDER BY 1",
    )
    .bind(device_id)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?)
}

/// Lowest, highest and average of one measured value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinMaxAvg {
    pub min: f64,
    pub max: f64,
    pub avg: f64,
}

/// Lowest, highest and average temperature and humidity of a set of readings.
/// `None` when there are no readings.
pub fn summary(readings: &[Reading]) -> Option<(MinMaxAvg, MinMaxAvg)> {
    if readings.is_empty() {
        return None;
    }
    let calc = |get: fn(&Reading) -> f64| {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut sum = 0.0;
        for r in readings {
            let v = get(r);
            min = min.min(v);
            max = max.max(v);
            sum += v;
        }
        MinMaxAvg {
            min,
            max,
            avg: sum / readings.len() as f64,
        }
    };
    Some((calc(|r| r.temp_c), calc(|r| r.rh)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_of_readings() {
        let r = |t, rh| Reading {
            measured_at: 0,
            temp_c: t,
            rh,
        };
        let (t, h) = summary(&[r(4.0, 60.0), r(8.0, 70.0), r(6.0, 80.0)]).unwrap();
        assert_eq!(t.min, 4.0);
        assert_eq!(t.max, 8.0);
        assert_eq!(t.avg, 6.0);
        assert_eq!(h.avg, 70.0);
        assert!(summary(&[]).is_none());
    }
}
