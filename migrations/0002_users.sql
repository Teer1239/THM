-- Milestone 2: people who can log in, their sessions, and an audit log.

CREATE TABLE users (
    id                   INTEGER PRIMARY KEY,
    -- Login name. COLLATE NOCASE: "Teer" and "teer" are the same user.
    username             TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    -- Name shown on the site, e.g. "Jan de Vries".
    display_name         TEXT    NOT NULL,
    -- Argon2id hash of the password (includes its own random salt).
    password_hash        TEXT    NOT NULL,
    role                 TEXT    NOT NULL CHECK (role IN ('admin', 'operator', 'viewer')),
    -- 1 after the admin set a temporary password: the user must pick a new one.
    must_change_password INTEGER NOT NULL DEFAULT 1,
    disabled             INTEGER NOT NULL DEFAULT 0,
    created_at           INTEGER NOT NULL,
    password_changed_at  INTEGER NOT NULL
);

-- One row per logged-in browser.
CREATE TABLE sessions (
    id           INTEGER PRIMARY KEY,
    -- HMAC of the cookie value with session.key. The cookie value itself is
    -- never stored, so a copy of the database cannot be used to log in.
    token_hash   TEXT    NOT NULL UNIQUE,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Random value every form must send back (protection against CSRF).
    csrf_token   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL
);

CREATE INDEX sessions_by_user ON sessions (user_id);

-- Who did what, and when. Shown to the admin on the "Logboek" page.
CREATE TABLE audit_log (
    id          INTEGER PRIMARY KEY,
    at          INTEGER NOT NULL,
    -- Kept as text so the entry survives when the user is deleted.
    actor       TEXT,
    action      TEXT    NOT NULL,
    detail      TEXT    NOT NULL DEFAULT '',
    ip          TEXT
);

CREATE INDEX audit_log_by_time ON audit_log (at);
