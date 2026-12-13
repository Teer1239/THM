-- Milestone 5: Telegram bot, alerts and status messages.

-- A website user who linked their Telegram account.
CREATE TABLE telegram_links (
    user_id      INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    -- Telegram's id for the private chat with this user.
    chat_id      INTEGER NOT NULL UNIQUE,
    linked_at    INTEGER NOT NULL,
    -- Quiet hours (local time, whole hours 0-23). Non-urgent messages wait
    -- until quiet_end. Equal values mean "no quiet hours".
    quiet_start  INTEGER NOT NULL DEFAULT 22,
    quiet_end    INTEGER NOT NULL DEFAULT 7,
    -- Set by "/stil 2u": no alerts at all until this time.
    muted_until  INTEGER
);

-- One-time codes for linking. Only a hash is stored, like passwords.
CREATE TABLE telegram_codes (
    code_hash   TEXT    PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at  INTEGER NOT NULL
);

-- What the alert checker knows about each problem, so it sends an alert once,
-- repeats it at most every 6 hours, and sends "alles weer normaal" when it ends.
CREATE TABLE alert_state (
    -- 0 for problems with the Pi itself (no foreign key for that reason).
    device_id    INTEGER NOT NULL,
    -- 'vorst', 'warm', 'vochtig', 'schimmel', 'verbinding', or 'pi_*' (device 0)
    kind         TEXT    NOT NULL,
    active       INTEGER NOT NULL DEFAULT 0,
    since        INTEGER,
    last_sent_at INTEGER,
    PRIMARY KEY (device_id, kind)
);

-- Non-urgent messages held back during someone's quiet hours.
CREATE TABLE telegram_outbox (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    text        TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    send_after  INTEGER NOT NULL
);

-- Small facts the app remembers, e.g. which week's summary was sent.
CREATE TABLE app_state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
