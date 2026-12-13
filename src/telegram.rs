//! The Telegram bot.
//!
//! It talks to Telegram's HTTP API directly with `reqwest` (already used for
//! the weather), which keeps the program smaller than a full bot framework.
//! The bot connects outward to Telegram ("long polling"), so the Pi needs no
//! open port for it.
//!
//! Setup: create a bot with @BotFather in Telegram and put its token in the
//! `.env` file on the Pi as THM_TELEGRAM_TOKEN. Never commit the token.

use crate::{alerts, auth, notify, rate_limit::RateLimiter};
use anyhow::Context;
use serde::Deserialize;
use serde_json::json;
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::time::Duration;

/// A connection to one bot.
#[derive(Clone)]
pub struct Bot {
    client: reqwest::Client,
    /// "https://api.telegram.org/bot<token>". Contains the secret token, so
    /// it is never logged.
    base: String,
}

#[derive(Deserialize)]
struct ApiAnswer<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
}

#[derive(Deserialize)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<Message>,
}

#[derive(Deserialize)]
pub struct Message {
    pub chat: Chat,
    pub text: Option<String>,
}

#[derive(Deserialize)]
pub struct Chat {
    pub id: i64,
    /// "private" for a one-to-one chat. The bot ignores groups.
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Deserialize)]
struct Me {
    username: String,
}

impl Bot {
    /// `api` is normally "https://api.telegram.org" (other values are for tests).
    pub fn new(api: &str, token: &str) -> anyhow::Result<Self> {
        Ok(Self {
            // Longer than the 50 s that getUpdates may wait for news.
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(70))
                .build()?,
            base: format!("{}/bot{token}", api.trim_end_matches('/')),
        })
    }

    async fn call<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        body: serde_json::Value,
    ) -> anyhow::Result<T> {
        let answer: ApiAnswer<T> = self
            .client
            .post(format!("{}/{method}", self.base))
            .json(&body)
            .send()
            .await
            // `without_url`: the URL contains the token, keep it out of the logs.
            .map_err(|e| anyhow::anyhow!("Telegram not reachable: {}", e.without_url()))?
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("unexpected answer from Telegram: {}", e.without_url()))?;
        if !answer.ok {
            anyhow::bail!(
                "Telegram refused {method}: {}",
                answer.description.unwrap_or_default()
            );
        }
        answer.result.context("Telegram answer without result")
    }

    /// The bot's @name, which also checks that the token works.
    pub async fn username(&self) -> anyhow::Result<String> {
        Ok(self.call::<Me>("getMe", json!({})).await?.username)
    }

    pub async fn send(&self, chat_id: i64, text: &str) -> anyhow::Result<()> {
        self.call::<serde_json::Value>(
            "sendMessage",
            json!({ "chat_id": chat_id, "text": text, "disable_web_page_preview": true }),
        )
        .await?;
        Ok(())
    }

    /// Waits up to 50 seconds for new messages after `offset`.
    pub async fn updates(&self, offset: i64) -> anyhow::Result<Vec<Update>> {
        self.call(
            "getUpdates",
            json!({ "offset": offset, "timeout": 50, "allowed_updates": ["message"] }),
        )
        .await
    }

    pub async fn send_all(&self, messages: Vec<notify::Outgoing>) {
        for m in messages {
            if let Err(err) = self.send(m.chat_id, &m.text).await {
                tracing::warn!("telegram: {err:#}");
            }
        }
    }
}

const HELP: &str = "Commando's:\n\
/status – de laatste metingen\n\
/stil 2u – 2 uur geen meldingen (ook: /stil 30m, /stil uit)\n\
/weekoverzicht – het overzicht van de afgelopen 7 dagen\n\
/hulp – deze uitleg\n\n\
Stille uren en ontkoppelen stel je in op de website onder \"Telegram\".";

/// Reads "2u", "30m", "1 uur" → seconds. Between 1 minute and 7 days.
pub fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: i64 = digits.parse().ok()?;
    let unit = s[digits.len()..].trim();
    let secs = match unit {
        "m" | "min" | "minuut" | "minuten" => n * 60,
        "u" | "h" | "uur" | "" => n * 3600,
        "d" | "dag" | "dagen" => n * 86_400,
        _ => return None,
    };
    (60..=7 * 86_400).contains(&secs).then_some(secs)
}

/// Works out the answer to one incoming message. Returns `None` when the bot
/// should stay silent (strangers who send anything but a code get nothing).
pub async fn handle(
    db: &SqlitePool,
    chat_id: i64,
    text: &str,
    now: i64,
    code_attempts: &RateLimiter<i64>,
) -> anyhow::Result<Option<String>> {
    let text = text.trim();
    // "/start CODE" comes from the link on the website; a code can also be typed.
    let code = text.strip_prefix("/start").map(str::trim).unwrap_or(text);
    if notify::looks_like_code(code) {
        if !code_attempts.check(&chat_id) {
            return Ok(Some(
                "Te veel pogingen. Probeer het over een kwartier opnieuw.".into(),
            ));
        }
        return Ok(Some(
            match notify::redeem_code(db, code, chat_id, now).await? {
                Some(user_id) => {
                    let name = auth::find_user_by_id(db, user_id)
                        .await?
                        .map(|u| u.display_name)
                        .unwrap_or_default();
                    let username = auth::find_user_by_id(db, user_id)
                        .await?
                        .map(|u| u.username)
                        .unwrap_or_default();
                    let _ = auth::audit(db, Some(&username), "Telegram gekoppeld", "", None).await;
                    format!(
                        "Gekoppeld aan {name}. Je krijgt nu meldingen van de opslagmonitor.\n\n{HELP}"
                    )
                }
                None => "Deze koppelcode klopt niet of is verlopen. Maak een nieuwe op de website."
                    .into(),
            },
        ));
    }

    let Some(link) = notify::link_for_chat(db, chat_id).await? else {
        return Ok(None);
    };
    let (command, arg) = text.split_once(' ').unwrap_or((text, ""));
    // Telegram adds "@botname" to commands in some cases: "/status@mijnbot".
    let command = command.split('@').next().unwrap_or(command).to_lowercase();
    Ok(Some(match command.as_str() {
        "/status" => alerts::status_text(db, now).await?,
        "/stil" | "/stop" => {
            if arg.trim().eq_ignore_ascii_case("uit") {
                notify::mute(db, link.user_id, None).await?;
                "Meldingen staan weer aan.".into()
            } else {
                match parse_duration(if arg.is_empty() { "2u" } else { arg }) {
                    Some(secs) => {
                        notify::mute(db, link.user_id, Some(now + secs)).await?;
                        format!(
                            "Geen meldingen tot {}. Met /stil uit zet je ze eerder weer aan.",
                            crate::web::local_time(now + secs)
                        )
                    }
                    None => "Gebruik bijvoorbeeld /stil 2u of /stil 30m (maximaal 7 dagen).".into(),
                }
            }
        }
        "/weekoverzicht" => alerts::summary_text(db, now).await?,
        "/start" => "Je bent al gekoppeld.\n\n".to_string() + HELP,
        _ => HELP.into(),
    }))
}

/// Everything the bot does, forever: answer messages, and once a minute run
/// the checks and send what is due.
pub async fn run(db: SqlitePool, bot: Bot, data_dir: PathBuf, backup_dir: Option<PathBuf>) {
    // Remember the bot's name for the link on the website.
    match bot.username().await {
        Ok(name) => {
            let _ = notify::set_state(&db, "bot_username", &name).await;
            tracing::info!("telegram: bot @{name} ready");
        }
        Err(err) => tracing::warn!("telegram: {err:#}"),
    }

    // Tell the admins the monitor (re)started, e.g. after a power cut.
    let now = crate::devices::now();
    if let Ok(admins) = notify::admins(&db).await {
        let notes = notify::to_all(&admins, "ℹ️ De opslagmonitor is (opnieuw) gestart.", false);
        if let Ok(out) = notify::route(&db, notes, now).await {
            bot.send_all(out).await;
        }
    }

    // The checks run in their own task, so a slow Telegram poll never delays them.
    let checker_db = db.clone();
    let checker_bot = bot.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(err) =
                check_once(&checker_db, &checker_bot, &data_dir, backup_dir.as_deref()).await
            {
                tracing::warn!("alerts: {err:#}");
            }
        }
    });

    let code_attempts = RateLimiter::new(5, Duration::from_secs(15 * 60));
    // Where we left off, so a restart never answers old messages twice.
    let mut offset: i64 = notify::get_state(&db, "telegram_offset")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    loop {
        match bot.updates(offset).await {
            Ok(updates) => {
                for u in updates {
                    offset = offset.max(u.update_id + 1);
                    let _ = notify::set_state(&db, "telegram_offset", &offset.to_string()).await;
                    let Some(msg) = u.message else { continue };
                    let Some(text) = msg.text else { continue };
                    if msg.chat.kind != "private" {
                        continue;
                    }
                    let now = crate::devices::now();
                    match handle(&db, msg.chat.id, &text, now, &code_attempts).await {
                        Ok(Some(reply)) => {
                            if let Err(err) = bot.send(msg.chat.id, &reply).await {
                                tracing::warn!("telegram: {err:#}");
                            }
                        }
                        Ok(None) => {}
                        Err(err) => tracing::warn!("telegram: {err:#}"),
                    }
                }
            }
            Err(err) => {
                tracing::warn!("telegram: {err:#}");
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

/// One round of checks: sensors, the Pi, the weekly summary and messages
/// waiting for the end of someone's quiet hours.
pub async fn check_once(
    db: &SqlitePool,
    bot: &Bot,
    data_dir: &std::path::Path,
    backup_dir: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    let now = crate::devices::now();
    let mut notes = alerts::check_devices(db, now).await?;
    notes.extend(alerts::check_pi(db, data_dir, backup_dir, now).await?);
    notes.extend(alerts::weekly_summary(db, now).await?);
    let mut out = notify::route(db, notes, now).await?;
    out.extend(notify::due_from_outbox(db, now).await?);
    bot.send_all(out).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("2u"), Some(7200));
        assert_eq!(parse_duration("30m"), Some(1800));
        assert_eq!(parse_duration("1 uur"), Some(3600));
        assert_eq!(parse_duration("3"), Some(3 * 3600));
        assert_eq!(parse_duration("8d"), None);
        assert_eq!(parse_duration("abc"), None);
    }
}
