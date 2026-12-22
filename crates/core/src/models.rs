use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WatchRule {
    pub id: String,
    pub group_name: String,
    pub recipient_email: String,
    pub tracking_description: String,
    pub digest_hour: u8,
    pub digest_minute: u8,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewWatchRule {
    pub group_name: String,
    #[serde(default)]
    pub recipient_email: String,
    pub tracking_description: String,
    #[serde(default = "default_digest_hour")]
    pub digest_hour: u8,
    #[serde(default = "default_digest_minute")]
    pub digest_minute: u8,
}

fn default_digest_hour() -> u8 {
    21
}

fn default_digest_minute() -> u8 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateWatchRule {
    pub group_name: String,
    #[serde(default)]
    pub recipient_email: String,
    pub tracking_description: String,
    #[serde(default = "default_digest_hour")]
    pub digest_hour: u8,
    #[serde(default = "default_digest_minute")]
    pub digest_minute: u8,
    #[serde(default = "default_rule_enabled")]
    pub enabled: bool,
}

fn default_rule_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredMessage {
    pub id: String,
    pub group_jid: String,
    pub group_name: String,
    pub sender: String,
    pub text: String,
    pub is_poll: bool,
    pub poll_options: Vec<String>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotificationChannel {
    Ntfy,
    #[default]
    Email,
    Both,
}

impl NotificationChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ntfy => "ntfy",
            Self::Email => "email",
            Self::Both => "both",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw.trim() {
            "ntfy" => Self::Ntfy,
            "both" => Self::Both,
            _ => Self::Email,
        }
    }
}

pub fn default_ntfy_server_url() -> String {
    "https://ntfy.sh".to_string()
}

pub fn generate_ntfy_topic() -> String {
    let simple = Uuid::new_v4().simple().to_string();
    format!("rwd-{}", &simple[..12])
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmProviderKind {
    #[default]
    GeminiFlash,
    OpenAiCompatible,
    PollsOnly,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppSettings {
    #[serde(default)]
    pub notification_channel: NotificationChannel,
    #[serde(default = "default_ntfy_server_url")]
    pub ntfy_server_url: String,
    #[serde(default = "generate_ntfy_topic")]
    pub ntfy_topic: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_username: String,
    pub smtp_password: String,
    pub smtp_from: String,
    pub llm_provider: LlmProviderKind,
    pub llm_api_key: String,
    pub llm_model: String,
    pub llm_base_url: String,
}

impl std::fmt::Debug for AppSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppSettings")
            .field("notification_channel", &self.notification_channel)
            .field("ntfy_server_url", &self.ntfy_server_url)
            .field("ntfy_topic", &self.ntfy_topic)
            .field("smtp_host", &self.smtp_host)
            .field("smtp_port", &self.smtp_port)
            .field("smtp_username", &self.smtp_username)
            .field("smtp_password", &"[REDACTED]")
            .field("smtp_from", &self.smtp_from)
            .field("llm_provider", &self.llm_provider)
            .field("llm_api_key", &"[REDACTED]")
            .field("llm_model", &self.llm_model)
            .field("llm_base_url", &self.llm_base_url)
            .finish()
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            notification_channel: NotificationChannel::Email,
            ntfy_server_url: default_ntfy_server_url(),
            ntfy_topic: generate_ntfy_topic(),
            smtp_host: "smtp.resend.com".to_string(),
            smtp_port: 587,
            smtp_username: "resend".to_string(),
            smtp_password: String::new(),
            smtp_from: "onboarding@resend.dev".to_string(),
            llm_provider: LlmProviderKind::GeminiFlash,
            llm_api_key: String::new(),
            llm_model: "gemini-2.5-flash".to_string(),
            llm_base_url: "http://127.0.0.1:11434/v1".to_string(),
        }
    }
}

/// Safe projection of `AppSettings` that never exposes raw secrets over HTTP.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicSettings {
    pub notification_channel: NotificationChannel,
    pub ntfy_server_url: String,
    pub ntfy_topic: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_username: String,
    pub has_smtp_password: bool,
    pub smtp_from: String,
    pub llm_provider: LlmProviderKind,
    pub has_llm_api_key: bool,
    pub llm_model: String,
    pub llm_base_url: String,
}

impl From<&AppSettings> for PublicSettings {
    fn from(s: &AppSettings) -> Self {
        Self {
            notification_channel: s.notification_channel,
            ntfy_server_url: s.ntfy_server_url.clone(),
            ntfy_topic: s.ntfy_topic.clone(),
            smtp_host: s.smtp_host.clone(),
            smtp_port: s.smtp_port,
            smtp_username: s.smtp_username.clone(),
            has_smtp_password: !s.smtp_password.is_empty(),
            smtp_from: s.smtp_from.clone(),
            llm_provider: s.llm_provider.clone(),
            has_llm_api_key: !s.llm_api_key.is_empty(),
            llm_model: s.llm_model.clone(),
            llm_base_url: s.llm_base_url.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    AwaitingQr { qr_svg: String },
    Connected { groups_count: usize },
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DigestDecision {
    pub should_notify: bool,
    pub used_llm: bool,
    pub estimated_tokens: usize,
    pub polls_detected: usize,
    pub summary: String,
    pub action_items: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DigestLogEntry {
    pub id: String,
    pub rule_id: String,
    pub group_name: String,
    pub recipient_email: String,
    pub sent_at: DateTime<Utc>,
    pub should_notify: bool,
    pub email_sent: bool,
    pub used_llm: bool,
    pub estimated_tokens: usize,
    pub summary: String,
    #[serde(default)]
    pub is_scheduled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KnownGroup {
    pub jid: String,
    pub name: String,
}
