use std::sync::Arc;

use anyhow::{Context, Result, bail};
use chrono::{Duration, Local, Timelike, Utc};
use serde::Serialize;
use tokio::sync::watch;
use tracing::{error, info};
use uuid::Uuid;

use crate::analyzer::DigestAnalyzer;
use crate::filter::{FilteredBatch, prepare_digest_input};
use crate::models::{DigestDecision, DigestLogEntry, StoredMessage, WatchRule};
use crate::notifier::EmailNotifier;
use crate::storage::Storage;

#[derive(Debug, Clone, Serialize)]
pub struct DigestRunResult {
    pub rule: WatchRule,
    pub filtered: FilteredBatch,
    pub decision: DigestDecision,
    pub email_sent: bool,
    pub dry_run: bool,
}

#[derive(Clone)]
pub struct DigestPipeline {
    storage: Storage,
    analyzer: Arc<dyn DigestAnalyzer>,
    notifier: Arc<dyn EmailNotifier>,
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
        let rule = self
            .storage
            .get_rule(rule_id)?
            .with_context(|| format!("watch rule not found: {rule_id}"))?;

        let since = Utc::now() - Duration::hours(24);
        let raw_messages = self
            .storage
            .messages_for_group_since(&rule.group_name, since)?;
        let filtered = prepare_digest_input(&raw_messages);
        let settings = self.storage.get_settings()?;

        let decision = self.analyzer.analyze(&rule, &filtered, &settings).await?;

        let mut email_sent = false;
        if decision.should_notify && !dry_run {
            self.notifier
                .send_digest(&rule, &decision, &settings)
                .await?;
            email_sent = true;
        }

        if !dry_run {
            let today = Local::now().date_naive();
            let log_entry = DigestLogEntry {
                id: Uuid::new_v4().to_string(),
                rule_id: rule.id.clone(),
                group_name: rule.group_name.clone(),
                recipient_email: rule.recipient_email.clone(),
                sent_at: Utc::now(),
                should_notify: decision.should_notify,
                email_sent,
                used_llm: decision.used_llm,
                estimated_tokens: decision.estimated_tokens,
                summary: decision.summary.clone(),
                is_scheduled,
            };
            self.storage.record_digest_log(&log_entry, today)?;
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

    /// Background daily scheduler: checks every 60s whether any enabled watch rule
    /// reached its configured local hour:minute and hasn't run yet today.
    /// Exits gracefully when `shutdown_rx` receives `true`.
    pub fn spawn_scheduler(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let pipeline = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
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
                let today = now.date_naive();
                let cur_hour = now.hour() as u8;
                let cur_min = now.minute() as u8;

                let rules = match pipeline.storage.list_rules() {
                    Ok(r) => r,
                    Err(err) => {
                        error!("scheduler failed to list rules: {err:#}");
                        continue;
                    }
                };

                for rule in rules.into_iter().filter(|r| r.enabled) {
                    if *shutdown_rx.borrow() {
                        info!("scheduler aborting pending rule checks due to shutdown");
                        break;
                    }
                    let reached_time =
                        (cur_hour, cur_min) >= (rule.digest_hour, rule.digest_minute);
                    if !reached_time {
                        continue;
                    }
                    match pipeline.storage.has_run_for_date(&rule.id, today) {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(err) => {
                            error!("scheduler failed checking run log: {err:#}");
                            continue;
                        }
                    }

                    info!(
                        "running scheduled daily digest for group '{}'",
                        rule.group_name
                    );
                    if let Err(err) = pipeline.run_rule_internal(&rule.id, false, true).await {
                        error!(
                            "scheduled digest failed for group '{}': {err:#}",
                            rule.group_name
                        );
                    }
                }
            }
            info!("scheduler background task finished");
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::analyzer::SmartAnalyzer;
    use crate::models::{AppSettings, NewWatchRule, StoredMessage};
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
        ) -> Result<()> {
            self.sent.fetch_add(1, Ordering::SeqCst);
            Ok(())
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
            ) -> Result<()> {
                self.digests.fetch_add(1, Ordering::SeqCst);
                Ok(())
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
}
