pub mod analyzer;
pub mod filter;
pub mod models;
pub mod notifier;
pub mod pipeline;
pub mod storage;
pub mod whatsapp;

pub use analyzer::{DigestAnalyzer, SmartAnalyzer};
pub use filter::{FilteredBatch, PollSummary, is_noise_message, prepare_digest_input};
pub use models::*;
pub use notifier::{EmailNotifier, MultiNotifier, NtfyNotifier, SmtpNotifier};
pub use pipeline::{
    DigestPipeline, DigestRunResult, RuleRetryState, ScheduledRuleRunResult, ScheduledRuleStatus,
    calculate_retry_delay, is_permanent_error,
};
pub use storage::{DEFAULT_MESSAGE_RETENTION_DAYS, Storage};
pub use whatsapp::{WhatsAppBridge, remove_sqlite_session_files};
