# Upload API

This is the contract the microcontroller must follow. Any NB-IoT / LTE-M module
that can do an HTTPS POST with a header can use it.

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
  "rssi_dbm": -97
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

Unknown fields are rejected. The device is identified by its key, so no device
ID is sent. Bodies over 64 KB are refused.

## Responses

All responses are JSON.

| Status | Meaning | Body |
| --- | --- | --- |
| 200 | Stored | `{"stored": 2, "duplicates": 0, "settings": {"interval_s": 900}}`. A reading with a timestamp the server already has is counted as a duplicate and skipped. See [Settings](#settings). |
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
| `interval_s` | Seconds to wait before the next upload, 60 to 86400. Default 900 (15 minutes). |

New settings may be added later; a device should ignore settings it does not
know.

## Battery and signal

`battery_v` and `rssi_dbm` are stored with every upload that sends them, and
shown as a history to the admin. Send them whenever the module can measure
them; they help find a weak battery or a bad antenna position.

## Retries

A device should retry on network errors, 429 and 5xx (with a growing delay),
and keep the readings until it gets a 200. It should not retry 400, 401 or 409
with the same body.

## Getting a key

On the Pi:

```
storage-monitor device add opslag-1
```

The key is printed once. Lost it? `storage-monitor device rotate opslag-1`
gives a new one and disables the old one.
