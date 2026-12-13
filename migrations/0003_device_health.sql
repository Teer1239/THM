-- Milestone 3: device health history and settings sent back to the device.

-- How often the device should upload, in seconds. The server sends this back
-- in every upload answer, so it can be changed without visiting the device.
-- 900 s = 15 minutes, the interval chosen in the spec.
ALTER TABLE devices ADD COLUMN interval_s INTEGER NOT NULL DEFAULT 900;

-- Battery voltage and signal strength, one row per upload that reported them.
-- Shown as a history on the admin "Apparaten" page.
CREATE TABLE device_reports (
    id         INTEGER PRIMARY KEY,
    device_id  INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    at         INTEGER NOT NULL,
    battery_v  REAL,
    rssi_dbm   INTEGER
);

CREATE INDEX device_reports_by_time ON device_reports (device_id, at);
