use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{Duration, Local, Timelike, Utc};
use serde::Serialize;
use tracing::{error, info};
use uuid::Uuid;

use crate::analyzer::DigestAnalyzer;
use crate::filter::{FilteredBatch, prepare_digest_input};
use crate::models::{DigestDecision, DigestLogEntry, WatchRule};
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

    pub async fn run_rule(&self, rule_id: &str, dry_run: bool) -> Result<DigestRunResult> {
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

    /// Background daily scheduler: checks every 60s whether any enabled watch rule
    /// reached its configured local hour:minute and hasn't run yet today.
    pub fn spawn_scheduler(&self) {
        let pipeline = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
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
                    if let Err(err) = pipeline.run_rule(&rule.id, false).await {
                        error!(
                            "scheduled digest failed for group '{}': {err:#}",
                            rule.group_name
                        );
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::analyzer::SmartAnalyzer;
    use crate::models::{AppSettings, NewWatchRule, StoredMessage};

    struct CountingNotifier {
        sent: AtomicUsize,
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
        Ok(())
    }
}
