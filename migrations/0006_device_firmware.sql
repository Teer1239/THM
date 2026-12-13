-- Sensor firmware support (LilyGO T-A7670E).

-- How often the device measures, in seconds. Separate from `interval_s`
-- (how often it uploads), so a battery device can measure every 15 minutes
-- but send a batch less often. Sent back in every upload answer.
ALTER TABLE devices ADD COLUMN measure_s INTEGER NOT NULL DEFAULT 900;

-- The firmware version the device last reported, for the admin page.
ALTER TABLE devices ADD COLUMN fw TEXT;
