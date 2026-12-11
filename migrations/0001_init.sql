-- First version of the database.
-- All times are stored as Unix timestamps (seconds since 1970-01-01, UTC).

-- One row per sensor device that is allowed to upload.
CREATE TABLE devices (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL UNIQUE,
    -- SHA-256 hash (hex) of the device's API key. The key itself is never stored.
    key_hash     TEXT    NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    -- Set when the admin revokes the key. A revoked device cannot upload.
    revoked_at   INTEGER,
    -- Highest upload sequence number seen so far (replay protection).
    last_seq     INTEGER,
    last_seen_at INTEGER,
    battery_v    REAL,
    rssi_dbm     INTEGER
);

-- One row per measurement.
CREATE TABLE readings (
    id          INTEGER PRIMARY KEY,
    device_id   INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    measured_at INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    temp_c      REAL    NOT NULL,
    rh          REAL    NOT NULL,
    -- The same device cannot have two readings for the same moment.
    UNIQUE (device_id, measured_at)
);

CREATE INDEX readings_by_time ON readings (device_id, measured_at);
