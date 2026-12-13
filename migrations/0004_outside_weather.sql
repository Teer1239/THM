-- Milestone 4: outside weather near the storage unit, one row per hour,
-- fetched from Open-Meteo (KNMI model). Shown beside the inside values.
CREATE TABLE outside_readings (
    -- Start of the hour, Unix time (UTC).
    at      INTEGER PRIMARY KEY,
    temp_c  REAL NOT NULL,
    rh      REAL NOT NULL
);
