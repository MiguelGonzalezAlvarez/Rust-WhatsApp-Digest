use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Duration, Local, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::analyzer::DigestAnalyzer;
use crate::filter::{FilteredBatch, prepare_digest_input};
use crate::models::{DigestDecision, DigestLogEntry, StoredMessage, WatchRule};
use crate::notifier::EmailNotifier;
use crate::storage::Storage;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DigestRunResult {
    pub rule: WatchRule,
    pub filtered: FilteredBatch,
    pub decision: DigestDecision,
    pub email_sent: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRetryState {
    pub date: NaiveDate,
    pub attempts: u32,
    pub last_attempt_at: Option<DateTime<Local>>,
    pub next_retry_at: Option<DateTime<Local>>,
    pub permanent_failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledRuleStatus {
    Executed(Box<DigestRunResult>),
    AlreadyRunToday,
    NotDueYet {
        due_hour: u8,
        due_minute: u8,
    },
    RetryBackoff {
        next_retry_at: DateTime<Local>,
        attempt: u32,
    },
    MaxRetriesReached {
        attempts: u32,
    },
    PermanentFailure {
        reason: String,
    },
    TransientFailure {
        error: String,
        attempt: u32,
        next_retry_at: Option<DateTime<Local>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledRuleRunResult {
    pub rule_id: String,
    pub group_name: String,
    pub status: ScheduledRuleStatus,
}

pub const MAX_RETRIES: u32 = 3;
pub const DEFAULT_DIGEST_LOOKBACK_HOURS: i64 = 24;
pub const MAX_DIGEST_LOOKBACK_HOURS: i64 = 48;

pub fn calculate_retry_delay(attempt: u32) -> Duration {
    match attempt {
        1 => Duration::minutes(5),
        2 => Duration::minutes(15),
        _ => Duration::minutes(45),
    }
}

pub fn is_permanent_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(req_err) = cause.downcast_ref::<reqwest::Error>()
            && let Some(status) = req_err.status()
        {
            let code = status.as_u16();
            if code == 400 || code == 401 || code == 403 || code == 404 || code == 422 {
                return true;
            }
        }
    }

    let msg = err.to_string().to_lowercase();
    msg.contains("400")
        || msg.contains("401")
        || msg.contains("403")
        || msg.contains("404")
        || msg.contains("422")
        || msg.contains("unauthorized")
        || msg.contains("forbidden")
        || msg.contains("invalid recipient")
        || msg.contains("invalid email")
        || msg.contains("invalid smtp")
        || msg.contains("cannot be empty")
        || msg.contains("not configured")
        || msg.contains("credentials are not configured")
        || msg.contains("535")
        || msg.contains("authentication failed")
        || msg.contains("bad credentials")
        || msg.contains("watch rule not found")
        || msg.contains("not found: rule")
        || msg.contains("invalid topic")
        || msg.contains("topic contains forbidden characters")
        || msg.contains("does not send emails")
}

#[derive(Clone)]
pub struct DigestPipeline {
    storage: Storage,
    analyzer: Arc<dyn DigestAnalyzer>,
    notifier: Arc<dyn EmailNotifier>,
    retry_state: Arc<Mutex<HashMap<String, RuleRetryState>>>,
}

impl DigestPipeline {
    pub fn new(
        storage: Storage,
        analyzer: Arc<dyn DigestAnalyzer>,
        notifier: Arc<dyn EmailNotifier>,
    ) -> Self {
        Self {
            storage,
            analyzer,
            notifier,
            retry_state: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn retry_state(&self, rule_id: &str) -> Option<RuleRetryState> {
        self.retry_state
            .lock()
            .ok()
            .and_then(|map| map.get(rule_id).cloned())
    }

    pub fn clear_retry_state(&self) {
        if let Ok(mut map) = self.retry_state.lock() {
            map.clear();
        }
    }

    /// Runs a rule manually (`is_scheduled = false`), so it does not prevent the
    /// evening scheduled digest from running for the same date.
    pub async fn run_rule(&self, rule_id: &str, dry_run: bool) -> Result<DigestRunResult> {
        self.run_rule_internal(rule_id, dry_run, false).await
    }

    async fn run_rule_internal(
        &self,
        rule_id: &str,
        dry_run: bool,
        is_scheduled: bool,
    ) -> Result<DigestRunResult> {
        self.run_rule_internal_for_date(rule_id, dry_run, is_scheduled, Local::now().date_naive())
            .await
    }

    /// Computes the start of the message query window for a rule based on the last
    /// successful scheduled digest watermark, clamped between `[now - 48h, now]`.
    /// Falls back to `now - 24h` on the first run when no watermark exists.
    pub fn calculate_digest_window_since(
        &self,
        rule_id: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>> {
        let max_lookback = Duration::hours(MAX_DIGEST_LOOKBACK_HOURS);
        let default_lookback = Duration::hours(DEFAULT_DIGEST_LOOKBACK_HOURS);
        let earliest_allowed = now - max_lookback;

        match self.storage.last_scheduled_digest_sent_at(rule_id)? {
            Some(watermark) => {
                let clamped = watermark.max(earliest_allowed).min(now);
                Ok(clamped)
            }
            None => Ok(now - default_lookback),
        }
    }

    pub async fn run_rule_internal_for_date(
        &self,
        rule_id: &str,
        dry_run: bool,
        is_scheduled: bool,
        run_date: NaiveDate,
    ) -> Result<DigestRunResult> {
        self.run_rule_internal_at(rule_id, dry_run, is_scheduled, run_date, Utc::now())
            .await
    }

    pub async fn run_rule_internal_at(
        &self,
        rule_id: &str,
        dry_run: bool,
        is_scheduled: bool,
        run_date: NaiveDate,
        now: DateTime<Utc>,
    ) -> Result<DigestRunResult> {
        let rule = self
            .storage
            .get_rule(rule_id)?
            .with_context(|| format!("watch rule not found: {rule_id}"))?;

        let run_start = now;
        let since = self.calculate_digest_window_since(rule_id, run_start)?;
        let raw_messages = self
            .storage
            .messages_for_group_since(&rule.group_name, since)?;
        let filtered = prepare_digest_input(&raw_messages);
        let settings = self.storage.get_settings()?;

        let decision = self.analyzer.analyze(&rule, &filtered, &settings).await?;

        let mut email_sent = false;
        let mut delivery_warning = None;
        if decision.should_notify && !dry_run {
            delivery_warning = self
                .notifier
                .send_digest(&rule, &decision, &settings)
                .await?;
            email_sent = true;
        }

        if !dry_run {
            let summary = match delivery_warning {
                Some(warn) => format!("{}\n\n[Warning: {}]", decision.summary, warn),
                None => decision.summary.clone(),
            };
            let log_entry = DigestLogEntry {
                id: Uuid::new_v4().to_string(),
                rule_id: rule.id.clone(),
                group_name: rule.group_name.clone(),
                recipient_email: rule.recipient_email.clone(),
                sent_at: run_start,
                should_notify: decision.should_notify,
                email_sent,
                used_llm: decision.used_llm,
                estimated_tokens: decision.estimated_tokens,
                summary,
                is_scheduled,
            };
            self.storage.record_digest_log(&log_entry, run_date)?;
        }

        Ok(DigestRunResult {
            rule,
            filtered,
            decision,
            email_sent,
            dry_run,
        })
    }

    /// Sends a Spanish SMTP verification email to `recipient` using the saved settings.
    pub async fn send_test_email(&self, recipient: &str) -> Result<()> {
        let recipient = recipient.trim();
        if recipient.is_empty() {
            bail!("recipient email address cannot be empty");
        }
        let settings = self.storage.get_settings()?;
        self.notifier.send_test_email(recipient, &settings).await
    }

    /// Sends a test notification through the currently configured channel
    /// (`ntfy`, `email`, or `both`) and returns a human-readable confirmation.
    pub async fn send_test_notification(&self, recipient_email: Option<&str>) -> Result<String> {
        let settings = self.storage.get_settings()?;
        let cleaned = recipient_email.map(str::trim).filter(|r| !r.is_empty());
        self.notifier
            .send_test_notification(cleaned, &settings)
            .await
    }

    /// Runs a realistic simulated dinner poll through `prepare_digest_input` ->
    /// `analyzer` -> optional `notifier` without inserting fake data into
    /// `messages` or marking the day's scheduled run as done.
    pub async fn simulate_poll_and_run(
        &self,
        rule_id: &str,
        send_email: bool,
    ) -> Result<DigestRunResult> {
        let rule = self
            .storage
            .get_rule(rule_id)?
            .with_context(|| format!("watch rule not found: {rule_id}"))?;

        let now = Utc::now();
        let simulated_messages = vec![
            StoredMessage {
                id: format!("sim-noise-{}", Uuid::new_v4()),
                group_jid: "simulated@g.us".to_string(),
                group_name: rule.group_name.clone(),
                sender: "Pepe (simulación)".to_string(),
                text: "jajajaja".to_string(),
                is_poll: false,
                poll_options: vec![],
                timestamp: now - Duration::minutes(5),
            },
            StoredMessage {
                id: format!("sim-poll-{}", Uuid::new_v4()),
                group_jid: "simulated@g.us".to_string(),
                group_name: rule.group_name.clone(),
                sender: "Carlos (simulación)".to_string(),
                text: "¿Cena este viernes?".to_string(),
                is_poll: true,
                poll_options: vec!["Voy".to_string(), "No puedo".to_string()],
                timestamp: now,
            },
        ];

        let filtered = prepare_digest_input(&simulated_messages);
        let settings = self.storage.get_settings()?;
        let decision = self.analyzer.analyze(&rule, &filtered, &settings).await?;

        let mut email_sent = false;
        if decision.should_notify && send_email {
            self.notifier
                .send_digest(&rule, &decision, &settings)
                .await?;
            email_sent = true;
        }

        Ok(DigestRunResult {
            rule,
            filtered,
            decision,
            email_sent,
            dry_run: !send_email,
        })
    }

    /// Evaluates all enabled watch rules against the given local datetime, running
    /// rules that are due and applying bounded exponential backoff and permanent error
    /// suppression. Returns a vector of execution summaries for each evaluated rule.
    pub async fn run_due_rules(&self, now: DateTime<Local>) -> Result<Vec<ScheduledRuleRunResult>> {
        let today = now.date_naive();
        let cur_hour = now.hour() as u8;
        let cur_min = now.minute() as u8;

        let rules = self.storage.list_rules()?;
        let mut results = Vec::new();

        for rule in rules.into_iter().filter(|r| r.enabled) {
            let reached_time = (cur_hour, cur_min) >= (rule.digest_hour, rule.digest_minute);
            if !reached_time {
                results.push(ScheduledRuleRunResult {
                    rule_id: rule.id.clone(),
                    group_name: rule.group_name.clone(),
                    status: ScheduledRuleStatus::NotDueYet {
                        due_hour: rule.digest_hour,
                        due_minute: rule.digest_minute,
                    },
                });
                continue;
            }

            if self.storage.has_run_for_date(&rule.id, today)? {
                results.push(ScheduledRuleRunResult {
                    rule_id: rule.id.clone(),
                    group_name: rule.group_name.clone(),
                    status: ScheduledRuleStatus::AlreadyRunToday,
                });
                continue;
            }

            let should_skip = {
                let mut lock = self
                    .retry_state
                    .lock()
                    .map_err(|e| anyhow!("mutex poison: {e}"))?;
                let state = lock
                    .entry(rule.id.clone())
                    .or_insert_with(|| RuleRetryState {
                        date: today,
                        attempts: 0,
                        last_attempt_at: None,
                        next_retry_at: None,
                        permanent_failure: None,
                    });

                if state.date != today {
                    *state = RuleRetryState {
                        date: today,
                        attempts: 0,
                        last_attempt_at: None,
                        next_retry_at: None,
                        permanent_failure: None,
                    };
                }

                if let Some(ref reason) = state.permanent_failure {
                    Some(ScheduledRuleStatus::PermanentFailure {
                        reason: reason.clone(),
                    })
                } else if state.attempts > MAX_RETRIES {
                    Some(ScheduledRuleStatus::MaxRetriesReached {
                        attempts: state.attempts,
                    })
                } else if let Some(next_retry) = state.next_retry_at {
                    if now < next_retry {
                        Some(ScheduledRuleStatus::RetryBackoff {
                            next_retry_at: next_retry,
                            attempt: state.attempts,
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            if let Some(status) = should_skip {
                results.push(ScheduledRuleRunResult {
                    rule_id: rule.id.clone(),
                    group_name: rule.group_name.clone(),
                    status,
                });
                continue;
            }

            info!(
                "running scheduled daily digest for group '{}'",
                rule.group_name
            );

            match self
                .run_rule_internal_at(&rule.id, false, true, today, now.with_timezone(&Utc))
                .await
            {
                Ok(run_result) => {
                    if let Ok(mut lock) = self.retry_state.lock() {
                        lock.remove(&rule.id);
                    }
                    results.push(ScheduledRuleRunResult {
                        rule_id: rule.id.clone(),
                        group_name: rule.group_name.clone(),
                        status: ScheduledRuleStatus::Executed(Box::new(run_result)),
                    });
                }
                Err(err) => {
                    let permanent = is_permanent_error(&err);
                    let mut lock = self
                        .retry_state
                        .lock()
                        .map_err(|e| anyhow!("mutex poison: {e}"))?;
                    let state = lock
                        .entry(rule.id.clone())
                        .or_insert_with(|| RuleRetryState {
                            date: today,
                            attempts: 0,
                            last_attempt_at: None,
                            next_retry_at: None,
                            permanent_failure: None,
                        });

                    state.attempts += 1;
                    state.last_attempt_at = Some(now);

                    let status = if permanent {
                        state.permanent_failure = Some(err.to_string());
                        state.next_retry_at = None;
                        error!(
                            "scheduled digest failed with permanent error for group '{}': {err:#}; suppressing retries for today",
                            rule.group_name
                        );
                        ScheduledRuleStatus::PermanentFailure {
                            reason: err.to_string(),
                        }
                    } else if state.attempts > MAX_RETRIES {
                        state.next_retry_at = None;
                        error!(
                            "scheduled digest for group '{}' failed (attempt {}): {err:#}; retry cap reached, no more retries today",
                            rule.group_name, state.attempts
                        );
                        ScheduledRuleStatus::MaxRetriesReached {
                            attempts: state.attempts,
                        }
                    } else {
                        let delay = calculate_retry_delay(state.attempts);
                        let next_retry = now + delay;
                        state.next_retry_at = Some(next_retry);
                        warn!(
                            "scheduled digest for group '{}' failed (attempt {}): {err:#}; backing off until {next_retry}",
                            rule.group_name, state.attempts
                        );
                        ScheduledRuleStatus::TransientFailure {
                            error: err.to_string(),
                            attempt: state.attempts,
                            next_retry_at: Some(next_retry),
                        }
                    };

                    results.push(ScheduledRuleRunResult {
                        rule_id: rule.id.clone(),
                        group_name: rule.group_name.clone(),
                        status,
                    });
                }
            }
        }

        Ok(results)
    }

    /// Background daily scheduler: checks every 60s whether any enabled watch rule
    /// reached its configured local hour:minute and hasn't run yet today.
    /// Also periodically prunes old messages (older than 7 days) to enforce data minimization.
    /// Exits gracefully when `shutdown_rx` receives `true`.
    pub fn spawn_scheduler(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let pipeline = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            let mut last_prune_date: Option<NaiveDate> = None;
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = async {
                        while !*shutdown_rx.borrow() {
                            if shutdown_rx.changed().await.is_err() {
                                break;
                            }
                        }
                    } => {
                        info!("scheduler received shutdown signal; stopping");
                        break;
                    }
                }

                if *shutdown_rx.borrow() {
                    break;
                }

                let now = Local::now();
                if let Err(err) = pipeline.run_due_rules(now).await {
                    error!("scheduler failed to evaluate due rules: {err:#}");
                }

                let today = now.date_naive();
                if last_prune_date != Some(today) {
                    match pipeline
                        .storage
                        .prune_old_messages(crate::storage::DEFAULT_MESSAGE_RETENTION_DAYS)
                    {
                        Ok(pruned) => {
                            if pruned > 0 {
                                info!(
                                    "pruned {pruned} old messages older than {} days",
                                    crate::storage::DEFAULT_MESSAGE_RETENTION_DAYS
                                );
                            }
                            last_prune_date = Some(today);
                        }
                        Err(err) => {
                            warn!("failed to prune old messages: {err:#}");
                        }
                    }
                }
            }
            info!("scheduler background task finished");
        })
    }

    /// Prunes messages older than `retention_days` from the underlying storage.
    pub fn prune_old_messages(&self, retention_days: u32) -> Result<usize> {
        self.storage.prune_old_messages(retention_days)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::analyzer::SmartAnalyzer;
    use crate::models::{AppSettings, NewWatchRule, NotificationChannel, StoredMessage};
    use crate::notifier::MultiNotifier;

    struct CountingNotifier {
        sent: AtomicUsize,
        test_sent: AtomicUsize,
    }

    #[async_trait]
    impl EmailNotifier for CountingNotifier {
        async fn send_digest(
            &self,
            _rule: &WatchRule,
            _decision: &DigestDecision,
            _settings: &AppSettings,
        ) -> Result<Option<String>> {
            self.sent.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }

        async fn send_test_email(&self, _recipient: &str, _settings: &AppSettings) -> Result<()> {
            self.test_sent.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn end_to_end_pipeline_sends_email_only_when_poll_detected() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Iturraldes House Festival".into(),
            recipient_email: "aroukig@gmail.com".into(),
            tracking_description: "Cena o encuesta para votar".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        // 1. Noise only -> should NOT send email, 0 tokens
        storage.store_message(&StoredMessage {
            id: "noise-1".into(),
            group_jid: "g1@g.us".into(),
            group_name: "Iturraldes House Festival".into(),
            sender: "Pepe".into(),
            text: "jajajaja".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: Utc::now(),
        })?;

        let dry = pipeline.run_rule(&rule.id, true).await?;
        assert!(!dry.decision.should_notify);
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 0);

        // 2. Native poll -> sends email at 0 LLM tokens
        storage.store_message(&StoredMessage {
            id: "poll-1".into(),
            group_jid: "g1@g.us".into(),
            group_name: "Iturraldes House Festival".into(),
            sender: "Ana".into(),
            text: "¿Cena este sábado?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: Utc::now(),
        })?;

        let live = pipeline.run_rule(&rule.id, false).await?;
        assert!(live.decision.should_notify);
        assert!(live.email_sent);
        assert_eq!(live.decision.estimated_tokens, 0);
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 1);

        let logs = storage.list_digest_logs(10)?;
        assert_eq!(logs.len(), 1);
        assert!(logs[0].email_sent);
        assert!(!logs[0].is_scheduled);

        // Manual run must not block today's scheduled run
        let today = Local::now().date_naive();
        assert!(!storage.has_run_for_date(&rule.id, today)?);

        // Scheduled run marks today as done
        let sched = pipeline.run_rule_internal(&rule.id, false, true).await?;
        assert!(sched.email_sent);
        assert!(storage.has_run_for_date(&rule.id, today)?);
        Ok(())
    }

    #[tokio::test]
    async fn send_test_email_and_simulate_poll_do_not_pollute_db_or_schedule() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Amigos de Muros".into(),
            recipient_email: "aroukig@gmail.com".into(),
            tracking_description: "Cena o encuesta".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        // Test email rejects empty recipient and sends for valid recipient
        assert!(pipeline.send_test_email("   ").await.is_err());
        pipeline.send_test_email("aroukig@gmail.com").await?;
        assert_eq!(notifier.test_sent.load(Ordering::SeqCst), 1);

        // Simulated poll with send_email = false
        let sim_dry = pipeline.simulate_poll_and_run(&rule.id, false).await?;
        assert!(sim_dry.decision.should_notify);
        assert_eq!(sim_dry.decision.polls_detected, 1);
        assert_eq!(sim_dry.decision.estimated_tokens, 0);
        assert!(!sim_dry.email_sent);
        assert!(sim_dry.dry_run);
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 0);

        // Simulated poll with send_email = true
        let sim_live = pipeline.simulate_poll_and_run(&rule.id, true).await?;
        assert!(sim_live.decision.should_notify);
        assert!(sim_live.email_sent);
        assert!(!sim_live.dry_run);
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 1);

        // Neither messages nor scheduled digest state were modified
        let stored =
            storage.messages_for_group_since(&rule.group_name, Utc::now() - Duration::hours(24))?;
        assert!(stored.is_empty());
        assert!(!storage.has_run_for_date(&rule.id, Local::now().date_naive())?);
        assert!(storage.list_digest_logs(10)?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn pipeline_dispatches_via_multi_notifier_for_all_channels() -> Result<()> {
        use crate::models::NotificationChannel;
        use crate::notifier::MultiNotifier;

        struct ChannelStub {
            channel: &'static str,
            digests: AtomicUsize,
            tests: AtomicUsize,
        }

        #[async_trait]
        impl EmailNotifier for ChannelStub {
            async fn send_digest(
                &self,
                _rule: &WatchRule,
                _decision: &DigestDecision,
                _settings: &AppSettings,
            ) -> Result<Option<String>> {
                self.digests.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }

            async fn send_test_email(
                &self,
                _recipient: &str,
                _settings: &AppSettings,
            ) -> Result<()> {
                self.tests.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }

            async fn send_test_notification(
                &self,
                recipient_email: Option<&str>,
                settings: &AppSettings,
            ) -> Result<String> {
                self.tests.fetch_add(1, Ordering::SeqCst);
                if self.channel == "ntfy" {
                    Ok(format!(
                        "Notificación push enviada a ntfy.sh/{}",
                        settings.ntfy_topic
                    ))
                } else {
                    let r = recipient_email
                        .ok_or_else(|| anyhow::anyhow!("missing recipient email"))?;
                    Ok(format!("Email enviado a {r}"))
                }
            }
        }

        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Muros".into(),
            recipient_email: String::new(),
            tracking_description: "Cena o encuesta".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        let ntfy = Arc::new(ChannelStub {
            channel: "ntfy",
            digests: AtomicUsize::new(0),
            tests: AtomicUsize::new(0),
        });
        let smtp = Arc::new(ChannelStub {
            channel: "smtp",
            digests: AtomicUsize::new(0),
            tests: AtomicUsize::new(0),
        });
        let multi = Arc::new(MultiNotifier::with_notifiers(ntfy.clone(), smtp.clone()));
        let pipeline = DigestPipeline::new(storage.clone(), Arc::new(SmartAnalyzer::new()), multi);

        // Default channel is Email (Resend) -> dispatches to SMTP
        let test_msg = pipeline
            .send_test_notification(Some("aroukig@gmail.com"))
            .await?;
        assert_eq!(test_msg, "Email enviado a aroukig@gmail.com");
        let sim = pipeline.simulate_poll_and_run(&rule.id, true).await?;
        assert!(sim.email_sent);
        assert_eq!(ntfy.digests.load(Ordering::SeqCst), 0);
        assert_eq!(smtp.digests.load(Ordering::SeqCst), 1);

        // Switch to Ntfy -> works with no recipient email and dispatches only to ntfy
        let mut settings = storage.get_settings()?;
        settings.notification_channel = NotificationChannel::Ntfy;
        storage.save_settings(&settings)?;
        let test_msg = pipeline.send_test_notification(None).await?;
        assert!(test_msg.contains("Notificación push enviada a ntfy.sh/rwd-"));
        pipeline.simulate_poll_and_run(&rule.id, true).await?;
        assert_eq!(ntfy.digests.load(Ordering::SeqCst), 1);
        assert_eq!(smtp.digests.load(Ordering::SeqCst), 1);

        // Switch to Both -> dispatches to both
        settings.notification_channel = NotificationChannel::Both;
        storage.save_settings(&settings)?;
        let test_msg = pipeline
            .send_test_notification(Some("aroukig@gmail.com"))
            .await?;
        assert!(test_msg.contains("Notificación push enviada a ntfy.sh/rwd-"));
        assert!(test_msg.contains("Email enviado a aroukig@gmail.com"));
        pipeline.simulate_poll_and_run(&rule.id, true).await?;
        assert_eq!(ntfy.digests.load(Ordering::SeqCst), 2);
        assert_eq!(smtp.digests.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[tokio::test]
    async fn scheduler_exits_cleanly_on_shutdown_signal() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let pipeline = DigestPipeline::new(
            storage,
            Arc::new(SmartAnalyzer::new()),
            Arc::new(MultiNotifier::new()),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = pipeline.spawn_scheduler(shutdown_rx);

        // Send shutdown signal
        let _ = shutdown_tx.send(true);

        let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle).await;
        assert!(res.is_ok(), "scheduler did not terminate within timeout");
        assert!(res.unwrap().is_ok(), "scheduler task joined with error");
        Ok(())
    }

    #[tokio::test]
    async fn scheduler_exits_immediately_if_already_shutdown() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let pipeline = DigestPipeline::new(
            storage,
            Arc::new(SmartAnalyzer::new()),
            Arc::new(MultiNotifier::new()),
        );
        let (_shutdown_tx, shutdown_rx) = watch::channel(true);
        let handle = pipeline.spawn_scheduler(shutdown_rx);

        let res = tokio::time::timeout(std::time::Duration::from_millis(500), handle).await;
        assert!(res.is_ok(), "scheduler did not terminate immediately");
        assert!(res.unwrap().is_ok(), "scheduler task joined with error");
        Ok(())
    }

    #[tokio::test]
    async fn test_run_due_rules_schedule_matching_and_already_run() -> Result<()> {
        use chrono::TimeZone;

        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Cena de Navidad".into(),
            recipient_email: "navidad@example.com".into(),
            tracking_description: "Encuesta o cena".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        // Simulated time before due time: 21:00 on Dec 16, 2026
        let before_time = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 0, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(before_time).await?;
        assert_eq!(res.len(), 1);
        assert_eq!(
            res[0].status,
            ScheduledRuleStatus::NotDueYet {
                due_hour: 21,
                due_minute: 30
            }
        );
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 0);

        // At due time: 21:30
        let due_time = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 30, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(due_time).await?;
        assert_eq!(res.len(), 1);
        match &res[0].status {
            ScheduledRuleStatus::Executed(run_result) => {
                assert_eq!(run_result.rule.id, rule.id);
            }
            other => panic!("expected Executed, got {other:?}"),
        }

        // Subsequent check at 21:31 on the same day -> AlreadyRunToday
        let after_time = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 31, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(after_time).await?;
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].status, ScheduledRuleStatus::AlreadyRunToday);
        Ok(())
    }

    #[tokio::test]
    async fn test_run_due_rules_bounded_retry_backoff_and_retry_cap() -> Result<()> {
        use chrono::TimeZone;
        use std::sync::atomic::AtomicBool;

        struct FailingNotifier {
            calls: AtomicUsize,
            should_fail: AtomicBool,
        }

        #[async_trait]
        impl EmailNotifier for FailingNotifier {
            async fn send_digest(
                &self,
                _rule: &WatchRule,
                _decision: &DigestDecision,
                _settings: &AppSettings,
            ) -> Result<Option<String>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.should_fail.load(Ordering::SeqCst) {
                    bail!("transient network timeout communicating with upstream mail server");
                }
                Ok(None)
            }

            async fn send_test_email(
                &self,
                _recipient: &str,
                _settings: &AppSettings,
            ) -> Result<()> {
                Ok(())
            }
        }

        let storage = Storage::open_in_memory()?;
        let _rule = storage.add_rule(NewWatchRule {
            group_name: "Amigos".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Cena".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        // Add a poll so should_notify = true and send_digest is called
        storage.store_message(&StoredMessage {
            id: "msg-poll-1".into(),
            group_jid: "amigos@g.us".into(),
            group_name: "Amigos".into(),
            sender: "User".into(),
            text: "¿Cena?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: Utc::now(),
        })?;

        let notifier = Arc::new(FailingNotifier {
            calls: AtomicUsize::new(0),
            should_fail: AtomicBool::new(true),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        // 1. Initial attempt at 21:30 -> fails
        let t0 = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 30, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t0).await?;
        assert_eq!(res.len(), 1);
        let next_retry_1 = match &res[0].status {
            ScheduledRuleStatus::TransientFailure {
                attempt,
                next_retry_at,
                ..
            } => {
                assert_eq!(*attempt, 1);
                assert_eq!(*next_retry_at, Some(t0 + Duration::minutes(5)));
                next_retry_at.unwrap()
            }
            other => panic!("expected TransientFailure(1), got {other:?}"),
        };
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 1);

        // 2. Check 1 minute later (21:31) -> skipped because in backoff window
        let t1 = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 31, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t1).await?;
        assert_eq!(res.len(), 1);
        assert_eq!(
            res[0].status,
            ScheduledRuleStatus::RetryBackoff {
                next_retry_at: next_retry_1,
                attempt: 1
            }
        );
        // Notifier was NOT called!
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 1);

        // 3. Retry 1 at 21:35 (after 5 min delay) -> fails, backoff 15m
        let res = pipeline.run_due_rules(next_retry_1).await?;
        let next_retry_2 = match &res[0].status {
            ScheduledRuleStatus::TransientFailure {
                attempt,
                next_retry_at,
                ..
            } => {
                assert_eq!(*attempt, 2);
                assert_eq!(*next_retry_at, Some(next_retry_1 + Duration::minutes(15)));
                next_retry_at.unwrap()
            }
            other => panic!("expected TransientFailure(2), got {other:?}"),
        };
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 2);

        // 4. Retry 2 at 21:50 (after 15 min delay) -> fails, backoff 45m
        let res = pipeline.run_due_rules(next_retry_2).await?;
        let next_retry_3 = match &res[0].status {
            ScheduledRuleStatus::TransientFailure {
                attempt,
                next_retry_at,
                ..
            } => {
                assert_eq!(*attempt, 3);
                assert_eq!(*next_retry_at, Some(next_retry_2 + Duration::minutes(45)));
                next_retry_at.unwrap()
            }
            other => panic!("expected TransientFailure(3), got {other:?}"),
        };
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 3);

        // 5. Retry 3 at 22:35 (after 45 min delay) -> fails, max retries reached!
        let res = pipeline.run_due_rules(next_retry_3).await?;
        match &res[0].status {
            ScheduledRuleStatus::MaxRetriesReached { attempts } => {
                assert_eq!(*attempts, 4);
            }
            other => panic!("expected MaxRetriesReached, got {other:?}"),
        }
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 4);

        // 6. Check at 23:00 -> immediately MaxRetriesReached without calling notifier again
        let t_late = Local
            .with_ymd_and_hms(2026, 12, 16, 23, 0, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t_late).await?;
        assert_eq!(
            res[0].status,
            ScheduledRuleStatus::MaxRetriesReached { attempts: 4 }
        );
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 4);

        // 7. Next day at 21:30 -> automatically resets retry state
        let t_next_day = Local
            .with_ymd_and_hms(2026, 12, 17, 21, 30, 0)
            .single()
            .unwrap();
        notifier.should_fail.store(false, Ordering::SeqCst);
        let res = pipeline.run_due_rules(t_next_day).await?;
        match &res[0].status {
            ScheduledRuleStatus::Executed(r) => {
                assert!(r.email_sent);
            }
            other => panic!("expected Executed on next day, got {other:?}"),
        }
        assert_eq!(notifier.calls.load(Ordering::SeqCst), 5);
        Ok(())
    }

    #[tokio::test]
    async fn test_run_due_rules_permanent_failure_fast_halt() -> Result<()> {
        use chrono::TimeZone;

        struct PermanentFailNotifier;

        #[async_trait]
        impl EmailNotifier for PermanentFailNotifier {
            async fn send_digest(
                &self,
                _rule: &WatchRule,
                _decision: &DigestDecision,
                _settings: &AppSettings,
            ) -> Result<Option<String>> {
                bail!("SMTP 535 5.7.8 Authentication credentials invalid");
            }

            async fn send_test_email(
                &self,
                _recipient: &str,
                _settings: &AppSettings,
            ) -> Result<()> {
                Ok(())
            }
        }

        let storage = Storage::open_in_memory()?;
        let _rule = storage.add_rule(NewWatchRule {
            group_name: "Amigos".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Cena".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        storage.store_message(&StoredMessage {
            id: "msg-poll-2".into(),
            group_jid: "amigos@g.us".into(),
            group_name: "Amigos".into(),
            sender: "User".into(),
            text: "¿Cena?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: Utc::now(),
        })?;

        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            Arc::new(PermanentFailNotifier),
        );

        let t0 = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 30, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t0).await?;
        assert_eq!(res.len(), 1);
        match &res[0].status {
            ScheduledRuleStatus::PermanentFailure { reason } => {
                assert!(reason.contains("535"));
            }
            other => panic!("expected PermanentFailure, got {other:?}"),
        }

        // Subsequent check at 21:31 on the same day halts immediately without retry
        let t1 = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 31, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t1).await?;
        assert_eq!(res.len(), 1);
        match &res[0].status {
            ScheduledRuleStatus::PermanentFailure { reason } => {
                assert!(reason.contains("535"));
            }
            other => panic!("expected PermanentFailure, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_pipeline_partial_both_delivery_prevents_duplicate_runs_and_records_warning()
    -> Result<()> {
        use chrono::TimeZone;
        use std::sync::atomic::AtomicBool;

        struct TestChannel {
            calls: AtomicUsize,
            should_fail: AtomicBool,
        }

        #[async_trait]
        impl EmailNotifier for TestChannel {
            async fn send_digest(
                &self,
                _rule: &WatchRule,
                _decision: &DigestDecision,
                _settings: &AppSettings,
            ) -> Result<Option<String>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.should_fail.load(Ordering::SeqCst) {
                    bail!("SMTP mail server connection refused");
                }
                Ok(None)
            }

            async fn send_test_email(
                &self,
                _recipient: &str,
                _settings: &AppSettings,
            ) -> Result<()> {
                Ok(())
            }
        }

        let storage = Storage::open_in_memory()?;
        let mut settings = storage.get_settings()?;
        settings.notification_channel = NotificationChannel::Both;
        storage.save_settings(&settings)?;

        let rule = storage.add_rule(NewWatchRule {
            group_name: "Amigos".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Cena".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;

        storage.store_message(&StoredMessage {
            id: "msg-poll-3".into(),
            group_jid: "amigos@g.us".into(),
            group_name: "Amigos".into(),
            sender: "User".into(),
            text: "¿Cena?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: Utc::now(),
        })?;

        let ntfy = Arc::new(TestChannel {
            calls: AtomicUsize::new(0),
            should_fail: AtomicBool::new(false), // ntfy succeeds
        });
        let smtp = Arc::new(TestChannel {
            calls: AtomicUsize::new(0),
            should_fail: AtomicBool::new(true), // smtp fails
        });
        let multi = Arc::new(MultiNotifier::with_notifiers(ntfy.clone(), smtp.clone()));
        let pipeline = DigestPipeline::new(storage.clone(), Arc::new(SmartAnalyzer::new()), multi);

        let t0 = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 30, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t0).await?;
        assert_eq!(res.len(), 1);
        match &res[0].status {
            ScheduledRuleStatus::Executed(run_res) => {
                assert!(run_res.email_sent);
            }
            other => panic!("expected Executed on partial success, got {other:?}"),
        }

        // Verify storage marks run as completed today
        let today = t0.date_naive();
        assert!(storage.has_run_for_date(&rule.id, today)?);

        // Verify digest_logs includes the warning
        let logs = storage.list_digest_logs(5)?;
        assert_eq!(logs.len(), 1);
        assert!(logs[0].email_sent);
        assert!(
            logs[0]
                .summary
                .contains("[Warning: push notification delivered via ntfy, but email failed")
        );

        // Subsequent check at 21:31 -> AlreadyRunToday (NO duplicate push notification!)
        let t1 = Local
            .with_ymd_and_hms(2026, 12, 16, 21, 31, 0)
            .single()
            .unwrap();
        let res = pipeline.run_due_rules(t1).await?;
        assert_eq!(res[0].status, ScheduledRuleStatus::AlreadyRunToday);
        assert_eq!(ntfy.calls.load(Ordering::SeqCst), 1); // exactly 1 push notification sent!

        Ok(())
    }

    #[test]
    fn test_is_permanent_error_classification() {
        assert!(is_permanent_error(&anyhow::anyhow!(
            "SMTP 535 Authentication credentials invalid"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "HTTP 401 Unauthorized"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!("HTTP 403 Forbidden")));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "invalid recipient email address"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "watch rule not found: 123"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "recipient email address cannot be empty"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "SMTP credentials are not configured in settings"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "ntfy server returned HTTP 400: Bad Request"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "ntfy server returned HTTP 404: Not Found"
        )));
        assert!(is_permanent_error(&anyhow::anyhow!(
            "HTTP 422 Unprocessable Entity"
        )));

        // Transient errors
        assert!(!is_permanent_error(&anyhow::anyhow!(
            "connection reset by peer"
        )));
        assert!(!is_permanent_error(&anyhow::anyhow!(
            "temporary network timeout"
        )));
        assert!(!is_permanent_error(&anyhow::anyhow!(
            "503 Service Unavailable"
        )));
    }

    #[tokio::test]
    async fn test_calculate_digest_window_since_defaults_and_clamping() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Window Test Group".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Encuestas".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            Arc::new(CountingNotifier {
                sent: AtomicUsize::new(0),
                test_sent: AtomicUsize::new(0),
            }),
        );

        let now = Utc::now();

        // 1. No watermark exists -> default 24h lookback
        let since_default = pipeline.calculate_digest_window_since(&rule.id, now)?;
        let diff_hours = (now - since_default).num_hours();
        assert_eq!(diff_hours, 24);

        // 2. Normal watermark 10 hours ago -> uses 10 hours ago
        let wm_normal = now - Duration::hours(10);
        storage.record_digest_log(
            &DigestLogEntry {
                id: "wm-10h".into(),
                rule_id: rule.id.clone(),
                group_name: rule.group_name.clone(),
                recipient_email: rule.recipient_email.clone(),
                sent_at: wm_normal,
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "wm-10h".into(),
                is_scheduled: true,
            },
            wm_normal.date_naive(),
        )?;
        let since_normal = pipeline.calculate_digest_window_since(&rule.id, now)?;
        assert_eq!(
            since_normal.timestamp_millis(),
            wm_normal.timestamp_millis()
        );

        // 3. Old watermark 60 hours ago (> 48h clamp) -> clamped to exactly 48 hours
        let wm_old = now - Duration::hours(60);
        let storage_old = Storage::open_in_memory()?;
        let rule_old = storage_old.add_rule(NewWatchRule {
            group_name: "Old Group".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Encuestas".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;
        storage_old.record_digest_log(
            &DigestLogEntry {
                id: "wm-60h".into(),
                rule_id: rule_old.id.clone(),
                group_name: rule_old.group_name.clone(),
                recipient_email: rule_old.recipient_email.clone(),
                sent_at: wm_old,
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "wm-60h".into(),
                is_scheduled: true,
            },
            wm_old.date_naive(),
        )?;
        let pipeline_old = DigestPipeline::new(
            storage_old,
            Arc::new(SmartAnalyzer::new()),
            Arc::new(CountingNotifier {
                sent: AtomicUsize::new(0),
                test_sent: AtomicUsize::new(0),
            }),
        );
        let since_clamped = pipeline_old.calculate_digest_window_since(&rule_old.id, now)?;
        assert_eq!(
            since_clamped.timestamp_millis(),
            (now - Duration::hours(48)).timestamp_millis()
        );

        // 4. Clock skew watermark in the future -> clamped to now
        let wm_future = now + Duration::hours(2);
        let storage_future = Storage::open_in_memory()?;
        let rule_future = storage_future.add_rule(NewWatchRule {
            group_name: "Future Group".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Encuestas".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;
        storage_future.record_digest_log(
            &DigestLogEntry {
                id: "wm-future".into(),
                rule_id: rule_future.id.clone(),
                group_name: rule_future.group_name.clone(),
                recipient_email: rule_future.recipient_email.clone(),
                sent_at: wm_future,
                should_notify: true,
                email_sent: true,
                used_llm: false,
                estimated_tokens: 0,
                summary: "wm-future".into(),
                is_scheduled: true,
            },
            wm_future.date_naive(),
        )?;
        let pipeline_future = DigestPipeline::new(
            storage_future,
            Arc::new(SmartAnalyzer::new()),
            Arc::new(CountingNotifier {
                sent: AtomicUsize::new(0),
                test_sent: AtomicUsize::new(0),
            }),
        );
        let since_future = pipeline_future.calculate_digest_window_since(&rule_future.id, now)?;
        assert_eq!(since_future.timestamp_millis(), now.timestamp_millis());

        Ok(())
    }

    #[tokio::test]
    async fn test_watermark_windowing_prevents_duplicate_polls_across_consecutive_runs()
    -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Dinner Club".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Cena viernes".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;
        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        let now = Utc::now();
        // Day 1: Poll message arrives 22 hours ago
        let p1_time = now - Duration::hours(22);
        storage.store_message(&StoredMessage {
            id: "poll-p1".into(),
            group_jid: "club@g.us".into(),
            group_name: "Dinner Club".into(),
            sender: "Elena".into(),
            text: "¿Cena este viernes?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: p1_time,
        })?;

        // Day 1 scheduled run executed 20 hours ago
        let day1_time = now - Duration::hours(20);
        let day1_date = day1_time.date_naive();
        let day1_res = pipeline
            .run_rule_internal_at(&rule.id, false, true, day1_date, day1_time)
            .await?;
        assert!(day1_res.decision.should_notify);
        assert_eq!(day1_res.decision.polls_detected, 1);
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 1);

        // Day 2: Second poll arrives 2 hours ago
        let p2_time = now - Duration::hours(2);
        storage.store_message(&StoredMessage {
            id: "poll-p2".into(),
            group_jid: "club@g.us".into(),
            group_name: "Dinner Club".into(),
            sender: "Marcos".into(),
            text: "¿Quién lleva el postre?".into(),
            is_poll: true,
            poll_options: vec!["Tarta".into(), "Helado".into()],
            timestamp: p2_time,
        })?;

        // Day 2 scheduled run executes now (20 hours after Day 1 run).
        // With fixed 24h window, Day 2 would look back to `now - 24h`, overlapping with P1 (`now - 22h`).
        // With watermark windowing, Day 2 looks back only to Day 1's watermark (`now - 20h`).
        let day2_date = now.date_naive();
        let day2_res = pipeline
            .run_rule_internal_at(&rule.id, false, true, day2_date, now)
            .await?;
        assert!(day2_res.decision.should_notify);
        // CRUCIAL: Exactly 1 poll detected in Day 2's run (P2), not 2 polls!
        assert_eq!(day2_res.decision.polls_detected, 1);
        assert_eq!(day2_res.filtered.total_raw_messages, 1);
        assert_eq!(day2_res.filtered.polls.len(), 1);
        assert_eq!(
            day2_res.filtered.polls[0].question,
            "¿Quién lleva el postre?"
        );
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 2);

        Ok(())
    }

    #[tokio::test]
    async fn test_watermark_windowing_captures_messages_during_laptop_sleep() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Sleep Group".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Encuesta".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;
        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        let now = Utc::now();
        // Day 1 scheduled run executed 35 hours ago (before laptop sleep)
        let day1_time = now - Duration::hours(35);
        storage.record_digest_log(
            &DigestLogEntry {
                id: "log-day1".into(),
                rule_id: rule.id.clone(),
                group_name: rule.group_name.clone(),
                recipient_email: rule.recipient_email.clone(),
                sent_at: day1_time,
                should_notify: false,
                email_sent: false,
                used_llm: false,
                estimated_tokens: 0,
                summary: "Day 1 empty run".into(),
                is_scheduled: true,
            },
            day1_time.date_naive(),
        )?;

        // Message arrived 30 hours ago while laptop was asleep
        let sleep_poll_time = now - Duration::hours(30);
        storage.store_message(&StoredMessage {
            id: "poll-during-sleep".into(),
            group_jid: "sleep@g.us".into(),
            group_name: "Sleep Group".into(),
            sender: "David".into(),
            text: "¿Plan de fin de semana?".into(),
            is_poll: true,
            poll_options: vec!["Playa".into(), "Montaña".into()],
            timestamp: sleep_poll_time,
        })?;

        // Laptop wakes up late now.
        // A naive 24h lookback would query from `now - 24h`, missing the message from 30h ago!
        // Watermark windowing queries since Day 1's watermark (35h ago, within 48h max clamp).
        let day2_res = pipeline
            .run_rule_internal_for_date(&rule.id, false, true, now.date_naive())
            .await?;

        assert!(day2_res.decision.should_notify);
        assert_eq!(day2_res.decision.polls_detected, 1);
        assert_eq!(day2_res.filtered.total_raw_messages, 1);
        assert_eq!(day2_res.filtered.polls.len(), 1);
        assert_eq!(
            day2_res.filtered.polls[0].question,
            "¿Plan de fin de semana?"
        );
        assert_eq!(notifier.sent.load(Ordering::SeqCst), 1);

        Ok(())
    }

    #[tokio::test]
    async fn test_manual_run_does_not_advance_scheduled_watermark() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let rule = storage.add_rule(NewWatchRule {
            group_name: "Manual Run Isolation Group".into(),
            recipient_email: "test@example.com".into(),
            tracking_description: "Encuesta".into(),
            digest_hour: 21,
            digest_minute: 30,
        })?;
        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );

        let now = Utc::now();
        // Day 1 scheduled run at T - 20h
        let day1_time = now - Duration::hours(20);
        storage.record_digest_log(
            &DigestLogEntry {
                id: "log-day1-sched".into(),
                rule_id: rule.id.clone(),
                group_name: rule.group_name.clone(),
                recipient_email: rule.recipient_email.clone(),
                sent_at: day1_time,
                should_notify: false,
                email_sent: false,
                used_llm: false,
                estimated_tokens: 0,
                summary: "Day 1 run".into(),
                is_scheduled: true,
            },
            day1_time.date_naive(),
        )?;

        // Message arrives at T - 12h
        let poll_midday_time = now - Duration::hours(12);
        storage.store_message(&StoredMessage {
            id: "poll-midday".into(),
            group_jid: "manual@g.us".into(),
            group_name: "Manual Run Isolation Group".into(),
            sender: "Sara".into(),
            text: "¿Almorzamos?".into(),
            is_poll: true,
            poll_options: vec!["Sí".into(), "No".into()],
            timestamp: poll_midday_time,
        })?;

        // User manually triggers run at T - 5h (is_scheduled = false)
        let manual_time = now - Duration::hours(5);
        let manual_res = pipeline
            .run_rule_internal_for_date(&rule.id, false, false, manual_time.date_naive())
            .await?;
        assert!(manual_res.decision.should_notify);
        assert_eq!(manual_res.decision.polls_detected, 1);

        // Verify watermark is STILL Day 1 (T - 20h), NOT manual run time (T - 5h)
        let current_watermark = storage.last_scheduled_digest_sent_at(&rule.id)?;
        assert_eq!(
            current_watermark.map(|w| w.timestamp_millis()),
            Some(day1_time.timestamp_millis())
        );

        // Day 2 scheduled evening run runs now at T.
        // It must query from Day 1 watermark (T - 20h), so midday message is NOT missed!
        let window_since = pipeline.calculate_digest_window_since(&rule.id, now)?;
        assert_eq!(
            window_since.timestamp_millis(),
            day1_time.timestamp_millis()
        );

        let day2_res = pipeline
            .run_rule_internal_for_date(&rule.id, false, true, now.date_naive())
            .await?;
        assert!(day2_res.decision.should_notify);
        assert_eq!(day2_res.decision.polls_detected, 1);
        assert_eq!(day2_res.filtered.total_raw_messages, 1);
        assert_eq!(day2_res.filtered.polls.len(), 1);
        assert_eq!(day2_res.filtered.polls[0].question, "¿Almorzamos?");

        Ok(())
    }

    #[test]
    fn pipeline_prune_old_messages_delegates_to_storage() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let notifier = Arc::new(CountingNotifier {
            sent: AtomicUsize::new(0),
            test_sent: AtomicUsize::new(0),
        });
        let pipeline =
            DigestPipeline::new(storage.clone(), Arc::new(SmartAnalyzer::new()), notifier);

        let now = Utc::now();
        storage.store_message(&StoredMessage {
            id: "msg-p1".into(),
            group_jid: "g@g.us".into(),
            group_name: "Group".into(),
            sender: "User".into(),
            text: "old".into(),
            is_poll: false,
            poll_options: vec![],
            timestamp: now - chrono::Duration::days(10),
        })?;

        let deleted = pipeline.prune_old_messages(7)?;
        assert_eq!(deleted, 1);
        Ok(())
    }
}
