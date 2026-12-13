# Upload API

This is the contract the microcontroller must follow. The planned device is a
LilyGO T-A7670E (ESP32 with an LTE Cat-1 modem), but any device that can do an
HTTPS POST with a header can use it.

## Request

```
POST /api/v1/readings
Authorization: Bearer <device key>
Content-Type: application/json
```

```json
{
  "seq": 1042,
  "readings": [
    { "t": "2026-12-11T15:00:00Z", "temp_c": 6.4, "rh": 71.2 },
    { "t": "2026-12-11T15:15:00Z", "temp_c": 6.3, "rh": 71.8 }
  ],
  "battery_v": 3.61,
  "rssi_dbm": -97,
  "fw": "1.0.0"
}
```

| Field | Required | Rules |
| --- | --- | --- |
| `seq` | yes | Whole number, 0 or higher. Must be **higher than in the previous accepted upload** (replay protection). Keep it in flash so it survives a reboot, or use the device's clock. |
| `readings` | yes | 1 to 96 readings. |
| `readings[].t` | see rules | Measurement time, RFC 3339 / ISO 8601 (UTC recommended). May be left out only when sending a single reading; the server then uses the time it received it. Not more than 5 minutes in the future or 30 days in the past. |
| `readings[].temp_c` | yes | Temperature in °C, -40 to 85. |
| `readings[].rh` | yes | Relative humidity in %, 0 to 100. |
| `battery_v` | no | Battery voltage, 0 to 10. |
| `rssi_dbm` | no | Signal strength in dBm, -200 to 0. |
| `fw` | no | Firmware version, 1 to 32 printable characters without spaces (for example `1.0.0`). Shown on the "Apparaten" page. |

Unknown fields are rejected. The device is identified by its key, so no device
ID is sent. Bodies over 64 KB are refused.

## Responses

All responses are JSON.

| Status | Meaning | Body |
| --- | --- | --- |
| 200 | Stored | `{"stored": 2, "duplicates": 0, "settings": {"interval_s": 900, "measure_s": 900}, "server_time": "2026-12-11T15:15:04Z"}`. A reading with a timestamp the server already has is counted as a duplicate and skipped. See [Settings](#settings) and [Clock](#clock). |
| 400 | Malformed body or values out of range | `{"error": "..."}` |
| 401 | Missing, wrong or revoked key | `{"error": "..."}` |
| 409 | `seq` not higher than the last accepted one | `{"error": "seq already used"}` |
| 413 | Body too large | |
| 429 | More than 60 uploads in the last hour | `{"error": "too many uploads"}` |

## Settings

Every 200 answer carries the settings the admin chose for this device on the
"Apparaten" page. The device should store them and use them from then on, so
they can be changed without visiting the storage unit.

| Setting | Meaning |
| --- | --- |
| `interval_s` | Seconds between uploads, 60 to 86400. Default 900 (15 minutes). |
| `measure_s` | Seconds between measurements, 60 to 86400. Default 900 (15 minutes). |

Measuring costs almost no power; uploading does. A battery device can measure
every 15 minutes and upload a batch every hour. If `interval_s / measure_s` is
more than 96, split the batch over several uploads.

The "geen verbinding" alert waits for the limit set on the Grenswaarden page
(default 60 minutes), or for two missed uploads plus 5 minutes if that is
longer.

## Clock

Every 200 answer has `server_time`, the server's UTC time in whole seconds.
The device can set its clock from it, so its reading times stay right even
when the mobile network gives no time. The first upload after a cold start can
send a single reading without `t`; the server then uses the time it received
it.

## Low battery

When `battery_v` drops below 3.5 V, admins get a Telegram message "batterij
bijna leeg". The all-clear follows once it is back at 3.7 V or more.

New settings may be added later; a device should ignore settings it does not
know.

## Battery and signal

`battery_v` and `rssi_dbm` are stored with every upload that sends them, and
shown as a history to the admin. Send them whenever the module can measure
them; they help find a weak battery or a bad antenna position.

## Retries

A device should retry on network errors, 429 and 5xx (with a growing delay),
and keep the readings until it gets a 200. It should not retry 400 or 401 with
the same body.

A 409 usually means an earlier upload did arrive but its answer was lost. Raise
`seq` and send the same readings again: the server skips the ones it already
has (they count as duplicates).

## Getting a key

On the Pi:

```
storage-monitor device add opslag-1
```

The key is printed once. Lost it? `storage-monitor device rotate opslag-1`
gives a new one and disables the old one.
