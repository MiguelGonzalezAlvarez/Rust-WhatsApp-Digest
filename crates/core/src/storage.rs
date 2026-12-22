use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::models::{
    AppSettings, DigestLogEntry, KnownGroup, LlmProviderKind, NewWatchRule, NotificationChannel,
    StoredMessage, UpdateWatchRule, WatchRule, default_ntfy_server_url, generate_ntfy_topic,
};

/// Formats a UTC timestamp into canonical ISO 8601 / RFC 3339 with millisecond precision and 'Z'.
/// Fixed at exactly 24 characters: `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn format_normalized_timestamp(dt: &DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Parses an RFC 3339 timestamp into a `DateTime<Utc>`, falling back to `Utc::now()` on error.
pub fn parse_timestamp(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

/// Default number of days to retain ingested messages before pruning.
pub const DEFAULT_MESSAGE_RETENTION_DAYS: u32 = 7;

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).context("failed to create database directory")?;
        }
        let conn = Connection::open(path).context("failed to open SQLite database")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if path.exists() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory SQLite")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS watch_rules (
                id TEXT PRIMARY KEY,
                group_name TEXT NOT NULL,
                recipient_email TEXT NOT NULL,
                tracking_description TEXT NOT NULL,
                digest_hour INTEGER NOT NULL DEFAULT 21,
                digest_minute INTEGER NOT NULL DEFAULT 30,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS known_groups (
                jid TEXT PRIMARY KEY,
                name TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                group_jid TEXT NOT NULL,
                group_name TEXT NOT NULL,
                sender TEXT NOT NULL,
                text TEXT NOT NULL,
                is_poll INTEGER NOT NULL DEFAULT 0,
                poll_options_json TEXT NOT NULL DEFAULT '[]',
                timestamp TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_messages_group_time
                ON messages(group_name, timestamp);
            CREATE INDEX IF NOT EXISTS idx_messages_lower_group_time
                ON messages(LOWER(group_name), timestamp);

            CREATE TABLE IF NOT EXISTS digest_logs (
                id TEXT PRIMARY KEY,
                rule_id TEXT NOT NULL,
                group_name TEXT NOT NULL,
                recipient_email TEXT NOT NULL,
                sent_at TEXT NOT NULL,
                run_date TEXT NOT NULL,
                should_notify INTEGER NOT NULL,
                email_sent INTEGER NOT NULL,
                used_llm INTEGER NOT NULL,
                estimated_tokens INTEGER NOT NULL,
                summary TEXT NOT NULL,
                is_scheduled INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS app_settings (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                notification_channel TEXT NOT NULL DEFAULT 'email',
                ntfy_server_url TEXT NOT NULL DEFAULT 'https://ntfy.sh',
                ntfy_topic TEXT NOT NULL DEFAULT '',
                smtp_host TEXT NOT NULL,
                smtp_port INTEGER NOT NULL,
                smtp_username TEXT NOT NULL,
                smtp_password TEXT NOT NULL,
                smtp_from TEXT NOT NULL,
                llm_provider TEXT NOT NULL,
                llm_api_key TEXT NOT NULL,
                llm_model TEXT NOT NULL,
                llm_base_url TEXT NOT NULL
            );
            "#,
        )
        .context("failed to initialize database schema")?;

        Self::migrate_digest_logs_is_scheduled(&conn)?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_digest_logs_rule_scheduled ON digest_logs(rule_id, is_scheduled, sent_at)",
            [],
        )
        .context("failed to create idx_digest_logs_rule_scheduled")?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_digest_logs_rule_date ON digest_logs(rule_id, run_date, is_scheduled)",
            [],
        )
        .context("failed to create idx_digest_logs_rule_date")?;
        Self::migrate_app_settings_ntfy_columns(&conn)?;
        Self::migrate_normalize_timestamps(&conn)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn migrate_digest_logs_is_scheduled(conn: &Connection) -> Result<()> {
        let mut stmt = conn.prepare("PRAGMA table_info(digest_logs)")?;
        let has_col = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .any(|name| name == "is_scheduled");

        if !has_col {
            conn.execute(
                "ALTER TABLE digest_logs ADD COLUMN is_scheduled INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .context("failed to migrate digest_logs.is_scheduled column")?;
        }
        Ok(())
    }

    fn migrate_app_settings_ntfy_columns(conn: &Connection) -> Result<()> {
        let mut stmt = conn.prepare("PRAGMA table_info(app_settings)")?;
        let existing_cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();

        let migrations = [
            (
                "notification_channel",
                "ALTER TABLE app_settings ADD COLUMN notification_channel TEXT NOT NULL DEFAULT 'email'",
            ),
            (
                "ntfy_server_url",
                "ALTER TABLE app_settings ADD COLUMN ntfy_server_url TEXT NOT NULL DEFAULT 'https://ntfy.sh'",
            ),
            (
                "ntfy_topic",
                "ALTER TABLE app_settings ADD COLUMN ntfy_topic TEXT NOT NULL DEFAULT ''",
            ),
        ];

        for (col, sql) in migrations {
            if !existing_cols.iter().any(|c| c == col) {
                conn.execute(sql, [])
                    .with_context(|| format!("failed to migrate app_settings.{col} column"))?;
            }
        }
        Ok(())
    }

    fn migrate_normalize_timestamps(conn: &Connection) -> Result<()> {
        let mut stmt = conn.prepare(
            "SELECT id, timestamp FROM messages WHERE timestamp NOT LIKE '%Z' OR LENGTH(timestamp) != 24",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let raw: String = row.get(1)?;
            Ok((id, raw))
        })?;
        let mut msgs_to_update = Vec::new();
        for r in rows {
            let (id, raw) = r?;
            if let Ok(parsed) = DateTime::parse_from_rfc3339(&raw) {
                let normalized = format_normalized_timestamp(&parsed.with_timezone(&Utc));
                msgs_to_update.push((id, normalized));
            }
        }
        for (id, norm) in msgs_to_update {
            conn.execute(
                "UPDATE messages SET timestamp = ?1 WHERE id = ?2",
                params![norm, id],
            )?;
        }

        let mut stmt = conn.prepare(
            "SELECT id, sent_at FROM digest_logs WHERE sent_at NOT LIKE '%Z' OR LENGTH(sent_at) != 24",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let raw: String = row.get(1)?;
            Ok((id, raw))
        })?;
        let mut logs_to_update = Vec::new();
        for r in rows {
            let (id, raw) = r?;
            if let Ok(parsed) = DateTime::parse_from_rfc3339(&raw) {
                let normalized = format_normalized_timestamp(&parsed.with_timezone(&Utc));
                logs_to_update.push((id, normalized));
            }
        }
        for (id, norm) in logs_to_update {
            conn.execute(
                "UPDATE digest_logs SET sent_at = ?1 WHERE id = ?2",
                params![norm, id],
            )?;
        }

        let mut stmt = conn.prepare(
            "SELECT id, created_at FROM watch_rules WHERE created_at NOT LIKE '%Z' OR LENGTH(created_at) != 24",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let raw: String = row.get(1)?;
            Ok((id, raw))
        })?;
        let mut rules_to_update = Vec::new();
        for r in rows {
            let (id, raw) = r?;
            if let Ok(parsed) = DateTime::parse_from_rfc3339(&raw) {
                let normalized = format_normalized_timestamp(&parsed.with_timezone(&Utc));
                rules_to_update.push((id, normalized));
            }
        }
        for (id, norm) in rules_to_update {
            conn.execute(
                "UPDATE watch_rules SET created_at = ?1 WHERE id = ?2",
                params![norm, id],
            )?;
        }

        Ok(())
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection mutex poisoned"))
    }

    pub fn add_rule(&self, input: NewWatchRule) -> Result<WatchRule> {
        let group_name = input.group_name.trim();
        let tracking_description = input.tracking_description.trim();
        if group_name.is_empty() || tracking_description.is_empty() {
            bail!("group_name and tracking_description cannot be empty");
        }
        let rule = WatchRule {
            id: Uuid::new_v4().to_string(),
            group_name: group_name.to_string(),
            recipient_email: input.recipient_email.trim().to_string(),
            tracking_description: tracking_description.to_string(),
            digest_hour: input.digest_hour.min(23),
            digest_minute: input.digest_minute.min(59),
            enabled: true,
            created_at: Utc::now(),
        };

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO watch_rules
             (id, group_name, recipient_email, tracking_description, digest_hour, digest_minute, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                rule.id,
                rule.group_name,
                rule.recipient_email,
                rule.tracking_description,
                i64::from(rule.digest_hour),
                i64::from(rule.digest_minute),
                i64::from(rule.enabled),
                format_normalized_timestamp(&rule.created_at),
            ],
        )?;
        Ok(rule)
    }

    pub fn set_rule_enabled(&self, id: &str, enabled: bool) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE watch_rules SET enabled = ?1 WHERE id = ?2",
            params![i64::from(enabled), id],
        )?;
        Ok(affected > 0)
    }

    pub fn update_rule(&self, id: &str, input: UpdateWatchRule) -> Result<Option<WatchRule>> {
        let group_name = input.group_name.trim();
        let tracking_description = input.tracking_description.trim();
        if group_name.is_empty() || tracking_description.is_empty() {
            bail!("group_name and tracking_description cannot be empty");
        }
        let recipient_email = input.recipient_email.trim();
        let digest_hour = input.digest_hour.min(23);
        let digest_minute = input.digest_minute.min(59);

        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE watch_rules
             SET group_name = ?1, recipient_email = ?2, tracking_description = ?3,
                 digest_hour = ?4, digest_minute = ?5, enabled = ?6
             WHERE id = ?7",
            params![
                group_name,
                recipient_email,
                tracking_description,
                i64::from(digest_hour),
                i64::from(digest_minute),
                i64::from(input.enabled),
                id,
            ],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        conn.query_row(
            "SELECT id, group_name, recipient_email, tracking_description, digest_hour, digest_minute, enabled, created_at
             FROM watch_rules WHERE id = ?1",
            params![id],
            |row| {
                let created_raw: String = row.get(7)?;
                let created_at = parse_timestamp(&created_raw);
                Ok(WatchRule {
                    id: row.get(0)?,
                    group_name: row.get(1)?,
                    recipient_email: row.get(2)?,
                    tracking_description: row.get(3)?,
                    digest_hour: row.get::<_, i64>(4)? as u8,
                    digest_minute: row.get::<_, i64>(5)? as u8,
                    enabled: row.get::<_, i64>(6)? != 0,
                    created_at,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_rules(&self) -> Result<Vec<WatchRule>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, group_name, recipient_email, tracking_description, digest_hour, digest_minute, enabled, created_at
             FROM watch_rules ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let created_raw: String = row.get(7)?;
            let created_at = parse_timestamp(&created_raw);
            Ok(WatchRule {
                id: row.get(0)?,
                group_name: row.get(1)?,
                recipient_email: row.get(2)?,
                tracking_description: row.get(3)?,
                digest_hour: row.get::<_, i64>(4)? as u8,
                digest_minute: row.get::<_, i64>(5)? as u8,
                enabled: row.get::<_, i64>(6)? != 0,
                created_at,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn get_rule(&self, id: &str) -> Result<Option<WatchRule>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT id, group_name, recipient_email, tracking_description, digest_hour, digest_minute, enabled, created_at
             FROM watch_rules WHERE id = ?1",
            params![id],
            |row| {
                let created_raw: String = row.get(7)?;
                let created_at = parse_timestamp(&created_raw);
                Ok(WatchRule {
                    id: row.get(0)?,
                    group_name: row.get(1)?,
                    recipient_email: row.get(2)?,
                    tracking_description: row.get(3)?,
                    digest_hour: row.get::<_, i64>(4)? as u8,
                    digest_minute: row.get::<_, i64>(5)? as u8,
                    enabled: row.get::<_, i64>(6)? != 0,
                    created_at,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn delete_rule(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute("DELETE FROM watch_rules WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    pub fn upsert_known_group(&self, jid: &str, name: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO known_groups (jid, name) VALUES (?1, ?2)
             ON CONFLICT(jid) DO UPDATE SET name = excluded.name",
            params![jid, name],
        )?;
        Ok(())
    }

    pub fn list_known_groups(&self) -> Result<Vec<KnownGroup>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT jid, name FROM known_groups ORDER BY name ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(KnownGroup {
                jid: row.get(0)?,
                name: row.get(1)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn resolve_group_name(&self, jid: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT name FROM known_groups WHERE jid = ?1",
            params![jid],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn store_message(&self, msg: &StoredMessage) -> Result<()> {
        let conn = self.lock_conn()?;
        let options_json = serde_json::to_string(&msg.poll_options)?;
        conn.execute(
            "INSERT OR IGNORE INTO messages
             (id, group_jid, group_name, sender, text, is_poll, poll_options_json, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                msg.id,
                msg.group_jid,
                msg.group_name,
                msg.sender,
                msg.text,
                i64::from(msg.is_poll),
                options_json,
                format_normalized_timestamp(&msg.timestamp),
            ],
        )?;
        Ok(())
    }

    /// Returns messages matching `group_name` (case-insensitive) since `since`.
    pub fn messages_for_group_since(
        &self,
        group_name: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<StoredMessage>> {
        let conn = self.lock_conn()?;
        let target = group_name.trim().to_lowercase();
        let since_str = format_normalized_timestamp(&since);
        let mut stmt = conn.prepare(
            "SELECT id, group_jid, group_name, sender, text, is_poll, poll_options_json, timestamp
             FROM messages
             WHERE (
                 LOWER(group_name) = ?1
                 OR LOWER(group_jid) = ?1
                 OR group_jid IN (SELECT jid FROM known_groups WHERE LOWER(name) = ?1)
                 OR LOWER(group_name) IN (SELECT LOWER(name) FROM known_groups WHERE LOWER(jid) = ?1)
             ) AND timestamp >= ?2
             ORDER BY timestamp ASC",
        )?;
        let rows = stmt.query_map(params![target, since_str], |row| {
            let options_raw: String = row.get(6)?;
            let poll_options: Vec<String> = serde_json::from_str(&options_raw).unwrap_or_default();
            let ts_raw: String = row.get(7)?;
            let timestamp = parse_timestamp(&ts_raw);
            Ok(StoredMessage {
                id: row.get(0)?,
                group_jid: row.get(1)?,
                group_name: row.get(2)?,
                sender: row.get(3)?,
                text: row.get(4)?,
                is_poll: row.get::<_, i64>(5)? != 0,
                poll_options,
                timestamp,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Deletes messages with timestamps strictly older than `retention_days` relative to `Utc::now()`.
    /// Returns the number of pruned rows.
    pub fn prune_old_messages(&self, retention_days: u32) -> Result<usize> {
        let conn = self.lock_conn()?;
        let cutoff = Utc::now() - chrono::Duration::days(i64::from(retention_days));
        let cutoff_str = format_normalized_timestamp(&cutoff);
        let deleted = conn.execute(
            "DELETE FROM messages WHERE timestamp < ?1",
            params![cutoff_str],
        )?;
        Ok(deleted)
    }

    /// Checks whether a group name or JID matches any enabled watch rule (case-insensitive).
    pub fn is_group_watched(&self, group_name_or_jid: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let target = group_name_or_jid.trim().to_lowercase();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM watch_rules
             WHERE enabled = 1 AND (
                 LOWER(group_name) = ?1
                 OR LOWER(group_name) IN (SELECT LOWER(name) FROM known_groups WHERE jid = ?1)
                 OR LOWER(group_name) IN (SELECT LOWER(jid) FROM known_groups WHERE LOWER(name) = ?1)
             )",
            params![target],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn record_digest_log(&self, entry: &DigestLogEntry, run_date: NaiveDate) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO digest_logs
             (id, rule_id, group_name, recipient_email, sent_at, run_date, should_notify, email_sent, used_llm, estimated_tokens, summary, is_scheduled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                entry.id,
                entry.rule_id,
                entry.group_name,
                entry.recipient_email,
                format_normalized_timestamp(&entry.sent_at),
                run_date.format("%Y-%m-%d").to_string(),
                i64::from(entry.should_notify),
                i64::from(entry.email_sent),
                i64::from(entry.used_llm),
                entry.estimated_tokens as i64,
                entry.summary,
                i64::from(entry.is_scheduled),
            ],
        )?;
        Ok(())
    }

    pub fn has_run_for_date(&self, rule_id: &str, run_date: NaiveDate) -> Result<bool> {
        let conn = self.lock_conn()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM digest_logs WHERE rule_id = ?1 AND run_date = ?2 AND is_scheduled = 1",
            params![rule_id, run_date.format("%Y-%m-%d").to_string()],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Returns the timestamp of the last successful scheduled digest log for `rule_id`,
    /// if one exists.
    pub fn last_scheduled_digest_sent_at(&self, rule_id: &str) -> Result<Option<DateTime<Utc>>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT sent_at FROM digest_logs
             WHERE rule_id = ?1 AND is_scheduled = 1
             ORDER BY sent_at DESC, rowid DESC
             LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![rule_id], |row| {
            let raw: String = row.get(0)?;
            Ok(parse_timestamp(&raw))
        })?;
        match rows.next() {
            Some(res) => Ok(Some(res?)),
            None => Ok(None),
        }
    }

    pub fn list_digest_logs(&self, limit: usize) -> Result<Vec<DigestLogEntry>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, rule_id, group_name, recipient_email, sent_at, should_notify, email_sent, used_llm, estimated_tokens, summary, is_scheduled
             FROM digest_logs ORDER BY sent_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            let sent_raw: String = row.get(4)?;
            let sent_at = parse_timestamp(&sent_raw);
            Ok(DigestLogEntry {
                id: row.get(0)?,
                rule_id: row.get(1)?,
                group_name: row.get(2)?,
                recipient_email: row.get(3)?,
                sent_at,
                should_notify: row.get::<_, i64>(5)? != 0,
                email_sent: row.get::<_, i64>(6)? != 0,
                used_llm: row.get::<_, i64>(7)? != 0,
                estimated_tokens: row.get::<_, i64>(8)? as usize,
                summary: row.get(9)?,
                is_scheduled: row.get::<_, i64>(10)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn get_settings(&self) -> Result<AppSettings> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT notification_channel, ntfy_server_url, ntfy_topic,
                        smtp_host, smtp_port, smtp_username, smtp_password, smtp_from,
                        llm_provider, llm_api_key, llm_model, llm_base_url
                 FROM app_settings WHERE id = 1",
                [],
                |row| {
                    let channel_raw: String = row.get(0)?;
                    let provider_raw: String = row.get(8)?;
                    let llm_provider = match provider_raw.as_str() {
                        "open_ai_compatible" => LlmProviderKind::OpenAiCompatible,
                        "polls_only" => LlmProviderKind::PollsOnly,
                        _ => LlmProviderKind::GeminiFlash,
                    };
                    Ok(AppSettings {
                        notification_channel: NotificationChannel::from_db_str(&channel_raw),
                        ntfy_server_url: row.get(1)?,
                        ntfy_topic: row.get(2)?,
                        smtp_host: row.get(3)?,
                        smtp_port: row.get::<_, i64>(4)? as u16,
                        smtp_username: row.get(5)?,
                        smtp_password: row.get(6)?,
                        smtp_from: row.get(7)?,
                        llm_provider,
                        llm_api_key: row.get(9)?,
                        llm_model: row.get(10)?,
                        llm_base_url: row.get(11)?,
                    })
                },
            )
            .optional()?;

        let mut settings = match row {
            Some(mut existing) => {
                let mut needs_persist = false;
                if existing.ntfy_server_url.trim().is_empty() {
                    existing.ntfy_server_url = default_ntfy_server_url();
                    needs_persist = true;
                }
                if existing.ntfy_topic.trim().is_empty() {
                    existing.ntfy_topic = generate_ntfy_topic();
                    needs_persist = true;
                }
                if needs_persist {
                    Self::save_settings_with_conn(&conn, &existing)?;
                }
                existing
            }
            None => {
                let defaults = AppSettings::default();
                Self::save_settings_with_conn(&conn, &defaults)?;
                defaults
            }
        };

        Self::apply_smtp_env_fallbacks(&mut settings);
        Ok(settings)
    }

    pub(crate) fn apply_smtp_env_fallbacks(settings: &mut AppSettings) {
        let db_has_no_smtp_creds = settings.smtp_password.is_empty();

        if (settings.smtp_host.trim().is_empty() || db_has_no_smtp_creds)
            && let Ok(val) = std::env::var("RWD_SMTP_HOST")
            && !val.trim().is_empty()
        {
            settings.smtp_host = val.trim().to_string();
        }
        if (settings.smtp_port == 0 || db_has_no_smtp_creds)
            && let Ok(val) = std::env::var("RWD_SMTP_PORT")
            && let Ok(port) = val.trim().parse::<u16>()
            && port > 0
        {
            settings.smtp_port = port;
        }
        if (settings.smtp_username.trim().is_empty() || db_has_no_smtp_creds)
            && let Ok(val) = std::env::var("RWD_SMTP_USERNAME")
            && !val.trim().is_empty()
        {
            settings.smtp_username = val.trim().to_string();
        }
        if settings.smtp_password.is_empty()
            && let Ok(val) = std::env::var("RWD_SMTP_PASSWORD")
            && !val.is_empty()
        {
            settings.smtp_password = val;
        }
        if (settings.smtp_from.trim().is_empty() || db_has_no_smtp_creds)
            && let Ok(val) = std::env::var("RWD_SMTP_FROM")
            && !val.trim().is_empty()
        {
            settings.smtp_from = val.trim().to_string();
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let conn = self.lock_conn()?;
        Self::save_settings_with_conn(&conn, settings)
    }

    fn save_settings_with_conn(conn: &Connection, settings: &AppSettings) -> Result<()> {
        let provider = match settings.llm_provider {
            LlmProviderKind::GeminiFlash => "gemini_flash",
            LlmProviderKind::OpenAiCompatible => "open_ai_compatible",
            LlmProviderKind::PollsOnly => "polls_only",
        };
        conn.execute(
            "INSERT INTO app_settings
             (id, notification_channel, ntfy_server_url, ntfy_topic, smtp_host, smtp_port, smtp_username, smtp_password, smtp_from, llm_provider, llm_api_key, llm_model, llm_base_url)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET
               notification_channel = excluded.notification_channel,
               ntfy_server_url = excluded.ntfy_server_url,
               ntfy_topic = excluded.ntfy_topic,
               smtp_host = excluded.smtp_host,
               smtp_port = excluded.smtp_port,
               smtp_username = excluded.smtp_username,
               smtp_password = excluded.smtp_password,
               smtp_from = excluded.smtp_from,
               llm_provider = excluded.llm_provider,
               llm_api_key = excluded.llm_api_key,
               llm_model = excluded.llm_model,
               llm_base_url = excluded.llm_base_url",
            params![
                settings.notification_channel.as_str(),
                settings.ntfy_server_url,
                settings.ntfy_topic,
                settings.smtp_host,
                i64::from(settings.smtp_port),
                settings.smtp_username,
                settings.smtp_password,
                settings.smtp_from,
                provider,
                settings.llm_api_key,
                settings.llm_model,
                settings.llm_base_url,
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crud_rules_and_messages() -> Result<()> {
        let store = Storage::open_in_memory()?;
        let rule = store.add_rule(NewWatchRule {
            group_name: "Amigos de Muros".into(),
            recipient_email: "aroukig@gmail.com".into(),
            tracking_description: "Avisar si hay cena o encuesta".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        assert!(store.is_group_watched("amigos de muros")?);
        assert!(!store.is_group_watched("Otro grupo")?);

        store.store_message(&StoredMessage {
            id: "m1".into(),
            group_jid: "123@g.us".into(),
            group_name: "Amigos de Muros".into(),
            sender: "Carlos".into(),
            text: "¿Cenamos el viernes?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: Utc::now(),
        })?;

        let msgs = store
            .messages_for_group_since("Amigos de Muros", Utc::now() - chrono::Duration::hours(1))?;
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].is_poll);

        assert!(store.delete_rule(&rule.id)?);
        assert!(!store.is_group_watched("Amigos de Muros")?);
        Ok(())
    }

    #[test]
    fn test_add_rule_validation_rejects_empty_fields() -> Result<()> {
        let store = Storage::open_in_memory()?;

        let res = store.add_rule(NewWatchRule {
            group_name: "   ".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "some desc".into(),
            digest_hour: 20,
            digest_minute: 0,
        });
        assert!(res.is_err());

        let res = store.add_rule(NewWatchRule {
            group_name: "Valid Group".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "\t\n  ".into(),
            digest_hour: 20,
            digest_minute: 0,
        });
        assert!(res.is_err());

        Ok(())
    }

    #[test]
    fn test_set_rule_enabled() -> Result<()> {
        let store = Storage::open_in_memory()?;
        let rule = store.add_rule(NewWatchRule {
            group_name: "Group A".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "test".into(),
            digest_hour: 12,
            digest_minute: 0,
        })?;
        assert!(rule.enabled);

        // Pause rule
        assert!(store.set_rule_enabled(&rule.id, false)?);
        let fetched = store.get_rule(&rule.id)?.unwrap();
        assert!(!fetched.enabled);

        // Resume rule
        assert!(store.set_rule_enabled(&rule.id, true)?);
        let fetched = store.get_rule(&rule.id)?.unwrap();
        assert!(fetched.enabled);

        // Unknown id
        assert!(!store.set_rule_enabled("non-existent-id", false)?);

        Ok(())
    }

    #[test]
    fn test_update_rule() -> Result<()> {
        let store = Storage::open_in_memory()?;
        let rule = store.add_rule(NewWatchRule {
            group_name: "Initial Group".into(),
            recipient_email: "old@example.com".into(),
            tracking_description: "old desc".into(),
            digest_hour: 10,
            digest_minute: 15,
        })?;

        // Update fields
        let updated = store.update_rule(
            &rule.id,
            UpdateWatchRule {
                group_name: "Updated Group".into(),
                recipient_email: "new@example.com".into(),
                tracking_description: "new desc".into(),
                digest_hour: 22,
                digest_minute: 45,
                enabled: false,
            },
        )?;
        assert!(updated.is_some());
        let updated = updated.unwrap();
        assert_eq!(updated.id, rule.id);
        assert_eq!(updated.group_name, "Updated Group");
        assert_eq!(updated.recipient_email, "new@example.com");
        assert_eq!(updated.tracking_description, "new desc");
        assert_eq!(updated.digest_hour, 22);
        assert_eq!(updated.digest_minute, 45);
        assert!(!updated.enabled);
        assert_eq!(
            updated.created_at.timestamp_millis(),
            rule.created_at.timestamp_millis()
        );

        // Empty validation in update_rule
        let empty_group = store.update_rule(
            &rule.id,
            UpdateWatchRule {
                group_name: "  ".into(),
                recipient_email: "new@example.com".into(),
                tracking_description: "new desc".into(),
                digest_hour: 22,
                digest_minute: 45,
                enabled: true,
            },
        );
        assert!(empty_group.is_err());

        let empty_desc = store.update_rule(
            &rule.id,
            UpdateWatchRule {
                group_name: "Updated Group".into(),
                recipient_email: "new@example.com".into(),
                tracking_description: "".into(),
                digest_hour: 22,
                digest_minute: 45,
                enabled: true,
            },
        );
        assert!(empty_desc.is_err());

        // Unknown id returns None
        let not_found = store.update_rule(
            "unknown-id",
            UpdateWatchRule {
                group_name: "Some Group".into(),
                recipient_email: "some@example.com".into(),
                tracking_description: "desc".into(),
                digest_hour: 10,
                digest_minute: 0,
                enabled: true,
            },
        )?;
        assert!(not_found.is_none());

        Ok(())
    }

    #[test]
    fn manual_run_does_not_block_scheduled_run_and_migrates_legacy_db() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("legacy.db");

        // Create a legacy digest_logs table without the is_scheduled column
        {
            let conn = Connection::open(&db_path)?;
            conn.execute_batch(
                "CREATE TABLE digest_logs (
                    id TEXT PRIMARY KEY,
                    rule_id TEXT NOT NULL,
                    group_name TEXT NOT NULL,
                    recipient_email TEXT NOT NULL,
                    sent_at TEXT NOT NULL,
                    run_date TEXT NOT NULL,
                    should_notify INTEGER NOT NULL,
                    email_sent INTEGER NOT NULL,
                    used_llm INTEGER NOT NULL,
                    estimated_tokens INTEGER NOT NULL,
                    summary TEXT NOT NULL
                );
                INSERT INTO digest_logs VALUES (
                    'legacy-1', 'rule-1', 'Muros', 'a@b.com',
                    '2026-12-09T10:00:00Z', '2026-12-09', 1, 1, 0, 0, 'legacy run'
                );",
            )?;
        }

        // Opening via Storage should safely migrate the table
        let store = Storage::open(&db_path)?;
        let today = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();

        // Legacy row defaulted to is_scheduled = 0, so scheduled run is not blocked
        assert!(!store.has_run_for_date("rule-1", today)?);

        // Recording a manual run also does not block scheduled run
        store.record_digest_log(
            &DigestLogEntry {
                id: "manual-1".into(),
                rule_id: "rule-1".into(),
                group_name: "Muros".into(),
                recipient_email: "a@b.com".into(),
                sent_at: Utc::now(),
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "manual".into(),
                is_scheduled: false,
            },
            today,
        )?;
        assert!(!store.has_run_for_date("rule-1", today)?);

        // Recording a scheduled run marks the date as done
        store.record_digest_log(
            &DigestLogEntry {
                id: "sched-1".into(),
                rule_id: "rule-1".into(),
                group_name: "Muros".into(),
                recipient_email: "a@b.com".into(),
                sent_at: Utc::now(),
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "scheduled".into(),
                is_scheduled: true,
            },
            today,
        )?;
        assert!(store.has_run_for_date("rule-1", today)?);

        let logs = store.list_digest_logs(10)?;
        assert_eq!(logs.len(), 3);
        assert!(logs.iter().any(|l| l.id == "sched-1" && l.is_scheduled));
        assert!(logs.iter().any(|l| l.id == "manual-1" && !l.is_scheduled));
        Ok(())
    }

    #[test]
    fn default_settings_use_resend_email_and_persist_stable_ntfy_topic() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("settings.db");

        let first_topic = {
            let store = Storage::open(&db_path)?;
            let first = store.get_settings()?;
            assert_eq!(first.notification_channel, NotificationChannel::Email);
            assert_eq!(first.smtp_host, "smtp.resend.com");
            assert_eq!(first.smtp_port, 587);
            assert_eq!(first.smtp_username, "resend");
            assert_eq!(first.smtp_from, "onboarding@resend.dev");
            assert!(first.smtp_password.is_empty());
            assert_eq!(first.ntfy_server_url, "https://ntfy.sh");
            assert!(first.ntfy_topic.starts_with("rwd-"));
            assert_eq!(first.ntfy_topic.len(), 16); // "rwd-" + 12 hex chars

            // Second call returns the exact same topic
            let second = store.get_settings()?;
            assert_eq!(second.ntfy_topic, first.ntfy_topic);
            first.ntfy_topic
        };

        // Reopening the DB keeps the same persisted topic and Resend defaults
        let reopened = Storage::open(&db_path)?;
        let loaded = reopened.get_settings()?;
        assert_eq!(loaded.notification_channel, NotificationChannel::Email);
        assert_eq!(loaded.smtp_host, "smtp.resend.com");
        assert_eq!(loaded.ntfy_topic, first_topic);
        Ok(())
    }

    #[test]
    fn migrates_legacy_app_settings_and_populates_empty_ntfy_topic() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("legacy_settings.db");

        {
            let conn = Connection::open(&db_path)?;
            conn.execute_batch(
                "CREATE TABLE app_settings (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    smtp_host TEXT NOT NULL,
                    smtp_port INTEGER NOT NULL,
                    smtp_username TEXT NOT NULL,
                    smtp_password TEXT NOT NULL,
                    smtp_from TEXT NOT NULL,
                    llm_provider TEXT NOT NULL,
                    llm_api_key TEXT NOT NULL,
                    llm_model TEXT NOT NULL,
                    llm_base_url TEXT NOT NULL
                );
                INSERT INTO app_settings VALUES (
                    1, 'smtp.gmail.com', 587, 'user@gmail.com', 'secret', 'user@gmail.com',
                    'gemini_flash', 'api-key', 'gemini-2.5-flash', 'http://127.0.0.1:11434/v1'
                );",
            )?;
        }

        let store = Storage::open(&db_path)?;
        let mut s1 = store.get_settings()?;
        assert_eq!(s1.notification_channel, NotificationChannel::Email);
        assert_eq!(s1.ntfy_server_url, "https://ntfy.sh");
        assert!(s1.ntfy_topic.starts_with("rwd-"));
        assert_eq!(s1.smtp_username, "user@gmail.com");

        // Debug must still redact secrets
        let dbg = format!("{s1:?}");
        assert!(!dbg.contains("secret"));
        assert!(!dbg.contains("api-key"));
        assert!(dbg.contains("[REDACTED]"));

        // Persisted topic stays stable on subsequent reads
        let s2 = store.get_settings()?;
        assert_eq!(s2.ntfy_topic, s1.ntfy_topic);

        // Switching to Ntfy and Both round-trips cleanly through SQLite
        s1.notification_channel = NotificationChannel::Ntfy;
        store.save_settings(&s1)?;
        assert_eq!(
            store.get_settings()?.notification_channel,
            NotificationChannel::Ntfy
        );

        s1.notification_channel = NotificationChannel::Both;
        store.save_settings(&s1)?;
        assert_eq!(
            store.get_settings()?.notification_channel,
            NotificationChannel::Both
        );

        // NewWatchRule deserializes without recipient_email
        let parsed: NewWatchRule = serde_json::from_str(
            r#"{"group_name":"Muros","tracking_description":"Cenas y encuestas"}"#,
        )?;
        assert_eq!(parsed.recipient_email, "");
        Ok(())
    }

    #[test]
    fn startup_race_preserves_messages_and_matches_bidirectionally() -> Result<()> {
        let store = Storage::open_in_memory()?;
        store.add_rule(NewWatchRule {
            group_name: "Padel Viernes".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Partidos de padel".into(),
            digest_hour: 20,
            digest_minute: 0,
        })?;

        let jid = "1203630123456789@g.us";

        // Before known_groups is populated: matching by JID is false unless known
        assert!(!store.is_group_watched(jid)?);

        // Populate known_groups (as on_connected or on-demand fetch does)
        store.upsert_known_group(jid, "Padel Viernes")?;

        // Now is_group_watched works bidirectionally with name and JID
        assert!(store.is_group_watched("Padel Viernes")?);
        assert!(store.is_group_watched("padel viernes")?);
        assert!(store.is_group_watched(jid)?);
        assert!(!store.is_group_watched("Unrelated Group")?);

        // Message arrived with group_name set to JID (pre-resolution startup race)
        store.store_message(&StoredMessage {
            id: "msg-race-1".into(),
            group_jid: jid.into(),
            group_name: jid.into(),
            sender: "Marcos".into(),
            text: "¿Quién juega el viernes?".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: Utc::now(),
        })?;

        // Message query by human-friendly group name still retrieves the message
        let msgs = store
            .messages_for_group_since("Padel Viernes", Utc::now() - chrono::Duration::hours(1))?;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, "msg-race-1");
        assert_eq!(msgs[0].text, "¿Quién juega el viernes?");

        Ok(())
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvGuard {
        saved: Vec<(&'static str, Option<String>)>,
    }

    impl EnvGuard {
        fn new(vars: &[(&'static str, Option<&str>)]) -> Self {
            let mut saved = Vec::new();
            for &(key, val) in vars {
                saved.push((key, std::env::var(key).ok()));
                // SAFETY: Tests are serialized via ENV_LOCK to prevent concurrent env mutation.
                unsafe {
                    match val {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
            }
            Self { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, val) in &self.saved {
                // SAFETY: Tests are serialized via ENV_LOCK to restore original env state.
                unsafe {
                    match val {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    #[test]
    fn test_apply_smtp_env_fallbacks_overrides_empty_credentials() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&[
            ("RWD_SMTP_HOST", Some("smtp.mailprovider.com")),
            ("RWD_SMTP_PORT", Some("465")),
            ("RWD_SMTP_USERNAME", Some("alerts@mailprovider.com")),
            ("RWD_SMTP_PASSWORD", Some("secret-token-123")),
            ("RWD_SMTP_FROM", Some("no-reply@mailprovider.com")),
        ]);

        let mut settings = AppSettings::default();
        // Defaults have empty smtp_password
        assert!(settings.smtp_password.is_empty());

        Storage::apply_smtp_env_fallbacks(&mut settings);

        assert_eq!(settings.smtp_host, "smtp.mailprovider.com");
        assert_eq!(settings.smtp_port, 465);
        assert_eq!(settings.smtp_username, "alerts@mailprovider.com");
        assert_eq!(settings.smtp_password, "secret-token-123");
        assert_eq!(settings.smtp_from, "no-reply@mailprovider.com");
    }

    #[test]
    fn test_apply_smtp_env_fallbacks_preserves_existing_configured_credentials() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&[
            ("RWD_SMTP_HOST", Some("smtp.env-override.com")),
            ("RWD_SMTP_PORT", Some("2525")),
            ("RWD_SMTP_USERNAME", Some("env-user@domain.com")),
            ("RWD_SMTP_PASSWORD", Some("env-password")),
            ("RWD_SMTP_FROM", Some("env-from@domain.com")),
        ]);

        let mut settings = AppSettings {
            smtp_host: "smtp.db-configured.com".into(),
            smtp_port: 587,
            smtp_username: "db-user".into(),
            smtp_password: "db-configured-password".into(),
            smtp_from: "db-from@domain.com".into(),
            ..AppSettings::default()
        };

        Storage::apply_smtp_env_fallbacks(&mut settings);

        // All configured values in DB must be preserved when password is present
        assert_eq!(settings.smtp_host, "smtp.db-configured.com");
        assert_eq!(settings.smtp_port, 587);
        assert_eq!(settings.smtp_username, "db-user");
        assert_eq!(settings.smtp_password, "db-configured-password");
        assert_eq!(settings.smtp_from, "db-from@domain.com");
    }

    #[test]
    fn test_apply_smtp_env_fallbacks_ignores_invalid_port_and_empty_values() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&[
            ("RWD_SMTP_HOST", Some("   ")),
            ("RWD_SMTP_PORT", Some("invalid-port")),
            ("RWD_SMTP_USERNAME", Some("")),
            ("RWD_SMTP_PASSWORD", Some("")),
            ("RWD_SMTP_FROM", Some("   ")),
        ]);

        let mut settings = AppSettings::default();
        let default_host = settings.smtp_host.clone();
        let default_port = settings.smtp_port;
        let default_username = settings.smtp_username.clone();
        let default_from = settings.smtp_from.clone();

        Storage::apply_smtp_env_fallbacks(&mut settings);

        // Invalid or empty env values must not overwrite default settings
        assert_eq!(settings.smtp_host, default_host);
        assert_eq!(settings.smtp_port, default_port);
        assert_eq!(settings.smtp_username, default_username);
        assert_eq!(settings.smtp_password, "");
        assert_eq!(settings.smtp_from, default_from);
    }

    #[test]
    fn test_storage_get_settings_applies_env_fallbacks_on_init() -> Result<()> {
        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard::new(&[
            ("RWD_SMTP_HOST", Some("smtp.headless-host.org")),
            ("RWD_SMTP_PORT", Some("587")),
            ("RWD_SMTP_USERNAME", Some("headless-user")),
            ("RWD_SMTP_PASSWORD", Some("headless-pass")),
            ("RWD_SMTP_FROM", Some("headless@host.org")),
        ]);

        let store = Storage::open_in_memory()?;
        let settings = store.get_settings()?;

        assert_eq!(settings.smtp_host, "smtp.headless-host.org");
        assert_eq!(settings.smtp_port, 587);
        assert_eq!(settings.smtp_username, "headless-user");
        assert_eq!(settings.smtp_password, "headless-pass");
        assert_eq!(settings.smtp_from, "headless@host.org");

        Ok(())
    }

    #[test]
    fn test_normalized_timestamp_format_and_lexicographical_ordering() -> Result<()> {
        let t1 = DateTime::parse_from_rfc3339("2026-12-19T18:00:00.000Z")?.with_timezone(&Utc);
        let t2 = DateTime::parse_from_rfc3339("2026-12-19T18:00:00.050Z")?.with_timezone(&Utc);
        let t3 = DateTime::parse_from_rfc3339("2026-12-19T18:00:01.000Z")?.with_timezone(&Utc);

        let s1 = format_normalized_timestamp(&t1);
        let s2 = format_normalized_timestamp(&t2);
        let s3 = format_normalized_timestamp(&t3);

        assert_eq!(s1.len(), 24);
        assert_eq!(s2.len(), 24);
        assert_eq!(s3.len(), 24);
        assert!(s1.ends_with('Z'));
        assert!(s2.ends_with('Z'));
        assert!(s3.ends_with('Z'));

        // Lexicographical string comparison must match chronological ordering
        assert!(s1 < s2);
        assert!(s2 < s3);

        let store = Storage::open_in_memory()?;
        store.store_message(&StoredMessage {
            id: "m-past".into(),
            group_jid: "group@g.us".into(),
            group_name: "Test Group".into(),
            sender: "Alice".into(),
            text: "earlier message".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: t1,
        })?;
        store.store_message(&StoredMessage {
            id: "m-exact".into(),
            group_jid: "group@g.us".into(),
            group_name: "Test Group".into(),
            sender: "Bob".into(),
            text: "exact boundary message".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: t2,
        })?;
        store.store_message(&StoredMessage {
            id: "m-future".into(),
            group_jid: "group@g.us".into(),
            group_name: "Test Group".into(),
            sender: "Charlie".into(),
            text: "later message".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: t3,
        })?;

        // Querying with since = t2 must return m-exact and m-future, excluding m-past
        let msgs = store.messages_for_group_since("Test Group", t2)?;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].id, "m-exact");
        assert_eq!(msgs[1].id, "m-future");

        Ok(())
    }

    #[test]
    fn test_last_scheduled_digest_sent_at() -> Result<()> {
        let store = Storage::open_in_memory()?;
        let rule_id = "rule-watermark-1";

        // Initially no scheduled run exists
        assert_eq!(store.last_scheduled_digest_sent_at(rule_id)?, None);

        // Recording a manual digest run (is_scheduled = false) must not set the scheduled watermark
        let manual_time = Utc::now() - chrono::Duration::hours(5);
        store.record_digest_log(
            &DigestLogEntry {
                id: "log-manual".into(),
                rule_id: rule_id.into(),
                group_name: "Test Group".into(),
                recipient_email: "test@example.com".into(),
                sent_at: manual_time,
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "manual test run".into(),
                is_scheduled: false,
            },
            manual_time.date_naive(),
        )?;
        assert_eq!(store.last_scheduled_digest_sent_at(rule_id)?, None);

        // Recording a scheduled digest run (is_scheduled = true) sets the watermark
        let scheduled_time_1 = Utc::now() - chrono::Duration::hours(24);
        store.record_digest_log(
            &DigestLogEntry {
                id: "log-sched-1".into(),
                rule_id: rule_id.into(),
                group_name: "Test Group".into(),
                recipient_email: "test@example.com".into(),
                sent_at: scheduled_time_1,
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "day 1 scheduled run".into(),
                is_scheduled: true,
            },
            scheduled_time_1.date_naive(),
        )?;
        let watermark_1 = store
            .last_scheduled_digest_sent_at(rule_id)?
            .expect("expected watermark");
        assert_eq!(
            watermark_1.timestamp_millis(),
            scheduled_time_1.timestamp_millis()
        );

        // Recording a later scheduled run updates the watermark
        let scheduled_time_2 = Utc::now() - chrono::Duration::hours(1);
        store.record_digest_log(
            &DigestLogEntry {
                id: "log-sched-2".into(),
                rule_id: rule_id.into(),
                group_name: "Test Group".into(),
                recipient_email: "test@example.com".into(),
                sent_at: scheduled_time_2,
                should_notify: false,
                email_sent: false,
                used_llm: false,
                estimated_tokens: 0,
                summary: "day 2 scheduled run (no polls)".into(),
                is_scheduled: true,
            },
            scheduled_time_2.date_naive(),
        )?;
        let watermark_2 = store
            .last_scheduled_digest_sent_at(rule_id)?
            .expect("expected watermark 2");
        assert_eq!(
            watermark_2.timestamp_millis(),
            scheduled_time_2.timestamp_millis()
        );

        // Different rule_id returns None
        assert_eq!(store.last_scheduled_digest_sent_at("other-rule")?, None);

        Ok(())
    }

    #[test]
    fn test_legacy_timestamp_migration_normalizes_existing_records() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("legacy_timestamps.db");

        // Create legacy DB schema and seed un-normalized timestamps
        {
            let conn = Connection::open(&db_path)?;
            conn.execute_batch(
                "CREATE TABLE watch_rules (
                    id TEXT PRIMARY KEY,
                    group_name TEXT NOT NULL,
                    recipient_email TEXT NOT NULL,
                    tracking_description TEXT NOT NULL,
                    digest_hour INTEGER NOT NULL DEFAULT 21,
                    digest_minute INTEGER NOT NULL DEFAULT 30,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE messages (
                    id TEXT PRIMARY KEY,
                    group_jid TEXT NOT NULL,
                    group_name TEXT NOT NULL,
                    sender TEXT NOT NULL,
                    text TEXT NOT NULL,
                    is_poll INTEGER NOT NULL DEFAULT 0,
                    poll_options_json TEXT NOT NULL DEFAULT '[]',
                    timestamp TEXT NOT NULL
                );
                CREATE TABLE digest_logs (
                    id TEXT PRIMARY KEY,
                    rule_id TEXT NOT NULL,
                    group_name TEXT NOT NULL,
                    recipient_email TEXT NOT NULL,
                    sent_at TEXT NOT NULL,
                    run_date TEXT NOT NULL,
                    should_notify INTEGER NOT NULL,
                    email_sent INTEGER NOT NULL,
                    used_llm INTEGER NOT NULL,
                    estimated_tokens INTEGER NOT NULL,
                    summary TEXT NOT NULL,
                    is_scheduled INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO messages VALUES (
                    'm-legacy', 'group@g.us', 'Legacy Group', 'Alice', 'legacy text', 0, '[]', '2026-12-19T18:00:00+00:00'
                );
                INSERT INTO digest_logs VALUES (
                    'log-legacy', 'rule-1', 'Legacy Group', 'test@test.com', '2026-12-18T21:30:00+00:00', '2026-12-18', 1, 1, 0, 0, 'legacy summary', 1
                );
                INSERT INTO watch_rules VALUES (
                    'rule-1', 'Legacy Group', 'test@test.com', 'track polls', 21, 30, 1, '2026-12-10T10:00:00+00:00'
                );",
            )?;
        }

        // Reopening through Storage::open must execute migrate_normalize_timestamps
        let store = Storage::open(&db_path)?;

        // Verify stored rows are normalized to 24 chars ending in Z
        let msgs = store.messages_for_group_since(
            "Legacy Group",
            DateTime::parse_from_rfc3339("2026-12-19T17:00:00Z")?.with_timezone(&Utc),
        )?;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, "m-legacy");

        // Verify direct DB values
        let conn = store.lock_conn()?;
        let raw_msg_ts: String = conn.query_row(
            "SELECT timestamp FROM messages WHERE id = 'm-legacy'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(raw_msg_ts, "2026-12-19T18:00:00.000Z");

        let raw_log_ts: String = conn.query_row(
            "SELECT sent_at FROM digest_logs WHERE id = 'log-legacy'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(raw_log_ts, "2026-12-18T21:30:00.000Z");

        let raw_rule_ts: String = conn.query_row(
            "SELECT created_at FROM watch_rules WHERE id = 'rule-1'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(raw_rule_ts, "2026-12-10T10:00:00.000Z");

        Ok(())
    }

    #[test]
    fn prune_old_messages_deletes_old_rows_and_preserves_recent() -> Result<()> {
        let store = Storage::open_in_memory()?;
        let now = Utc::now();

        // Old messages: 8 days ago and 14 days ago
        let old_msg_1 = StoredMessage {
            id: "msg-old-1".into(),
            group_jid: "group1@g.us".into(),
            group_name: "Group 1".into(),
            sender: "Alice".into(),
            text: "old message 8d".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: now - chrono::Duration::days(8),
        };
        let old_msg_2 = StoredMessage {
            id: "msg-old-2".into(),
            group_jid: "group1@g.us".into(),
            group_name: "Group 1".into(),
            sender: "Bob".into(),
            text: "old message 14d".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: now - chrono::Duration::days(14),
        };

        // Recent messages: 2 days ago and 1 hour ago
        let recent_msg_1 = StoredMessage {
            id: "msg-recent-1".into(),
            group_jid: "group1@g.us".into(),
            group_name: "Group 1".into(),
            sender: "Charlie".into(),
            text: "recent message 2d".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: now - chrono::Duration::days(2),
        };
        let recent_msg_2 = StoredMessage {
            id: "msg-recent-2".into(),
            group_jid: "group1@g.us".into(),
            group_name: "Group 1".into(),
            sender: "Dave".into(),
            text: "recent message 1h".into(),
            is_poll: true,
            poll_options: vec!["opt1".into(), "opt2".into()],
            timestamp: now - chrono::Duration::hours(1),
        };

        store.store_message(&old_msg_1)?;
        store.store_message(&old_msg_2)?;
        store.store_message(&recent_msg_1)?;
        store.store_message(&recent_msg_2)?;

        // Pruning with 7 days retention
        let pruned = store.prune_old_messages(7)?;
        assert_eq!(pruned, 2, "expected 2 old messages to be pruned");

        // Verify remaining messages
        let remaining =
            store.messages_for_group_since("Group 1", now - chrono::Duration::days(30))?;
        assert_eq!(remaining.len(), 2, "expected exactly 2 messages remaining");
        let ids: Vec<&str> = remaining.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"msg-recent-1"));
        assert!(ids.contains(&"msg-recent-2"));
        assert!(!ids.contains(&"msg-old-1"));
        assert!(!ids.contains(&"msg-old-2"));

        // Running prune again should delete 0
        let pruned_again = store.prune_old_messages(7)?;
        assert_eq!(pruned_again, 0, "subsequent prune should delete 0 messages");

        Ok(())
    }

    #[test]
    fn verify_indexes_and_busy_timeout_configured() -> Result<()> {
        let store = Storage::open_in_memory()?;
        let conn = store.lock_conn()?;

        // Verify busy_timeout is set to 5000ms
        let timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        assert_eq!(timeout, 5000, "busy_timeout should be 5000ms");

        // Verify expression and composite indexes
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='index'")?;
        let indexes: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();

        assert!(
            indexes.contains(&"idx_messages_lower_group_time".to_string()),
            "idx_messages_lower_group_time index must exist, found: {indexes:?}"
        );
        assert!(
            indexes.contains(&"idx_digest_logs_rule_date".to_string()),
            "idx_digest_logs_rule_date index must exist, found: {indexes:?}"
        );

        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn storage_open_enforces_0600_file_permissions_on_unix() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("digest.db");

        // Verify opening creates the database with 0600 mode
        let _store = Storage::open(&db_path)?;
        let meta = std::fs::metadata(&db_path)?;
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "digest.db file permissions should be 0600 (owner read/write only), got {mode:o}"
        );

        // Verify reopening an existing file with relaxed permissions hardens it back to 0600
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644))?;
        let _store2 = Storage::open(&db_path)?;
        let meta2 = std::fs::metadata(&db_path)?;
        let mode2 = meta2.permissions().mode() & 0o777;
        assert_eq!(
            mode2, 0o600,
            "reopening digest.db should harden permissions back to 0600, got {mode2:o}"
        );

        Ok(())
    }
}
