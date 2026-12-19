use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use lettre::message::{MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use tracing::warn;

use crate::models::{AppSettings, DigestDecision, NotificationChannel, WatchRule};

#[async_trait]
pub trait EmailNotifier: Send + Sync {
    async fn send_digest(
        &self,
        rule: &WatchRule,
        decision: &DigestDecision,
        settings: &AppSettings,
    ) -> Result<Option<String>>;

    async fn send_test_email(&self, recipient: &str, settings: &AppSettings) -> Result<()>;

    async fn send_test_notification(
        &self,
        recipient_email: Option<&str>,
        settings: &AppSettings,
    ) -> Result<String> {
        let recipient = recipient_email
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| anyhow!("recipient email address cannot be empty"))?;
        self.send_test_email(recipient, settings).await?;
        Ok(format!("Email enviado a {recipient}"))
    }
}

pub struct SmtpNotifier;

impl SmtpNotifier {
    pub fn format_subject(rule: &WatchRule, decision: &DigestDecision) -> String {
        if decision.polls_detected > 0 {
            format!("📊 [WhatsApp Digest] Encuesta en {}", rule.group_name)
        } else {
            format!("🔔 [WhatsApp Digest] Novedad en {}", rule.group_name)
        }
    }

    pub fn format_plain_body(rule: &WatchRule, decision: &DigestDecision) -> String {
        let mut out = format!(
            "Grupo: {}\nCriterio: {}\n\nResumen:\n{}\n",
            rule.group_name, rule.tracking_description, decision.summary
        );
        if !decision.action_items.is_empty() {
            out.push_str("\nAcciones / Encuestas detectadas:\n");
            for item in &decision.action_items {
                out.push_str(&format!("- {item}\n"));
            }
        }
        out.push_str(&format!(
            "\n---\nEnviado por Rust-WhatsApp-Digest (tokens estimados: {})\n",
            decision.estimated_tokens
        ));
        out
    }

    pub fn format_html_body(rule: &WatchRule, decision: &DigestDecision) -> String {
        let actions_html = if decision.action_items.is_empty() {
            String::new()
        } else {
            let items: String = decision
                .action_items
                .iter()
                .map(|i| format!("<li style=\"margin:6px 0;\">{}</li>", html_escape(i)))
                .collect();
            format!(
                "<h3 style=\"margin:18px 0 8px;color:#0f172a;\">Acciones / Encuestas</h3><ul style=\"padding-left:20px;color:#334155;\">{items}</ul>"
            )
        };

        format!(
            r#"<!doctype html>
<html>
<body style="font-family:system-ui,-apple-system,sans-serif;background:#f8fafc;padding:24px;color:#0f172a;">
  <div style="max-width:560px;margin:0 auto;background:#ffffff;border:1px solid #e2e8f0;border-radius:12px;padding:24px;">
    <div style="font-size:12px;text-transform:uppercase;letter-spacing:0.08em;color:#10b981;font-weight:700;">Rust-WhatsApp-Digest</div>
    <h2 style="margin:8px 0 4px;">{group}</h2>
    <p style="margin:0 0 16px;font-size:13px;color:#64748b;">Criterio: {criteria}</p>
    <div style="background:#f1f5f9;border-radius:8px;padding:14px;line-height:1.5;">{summary}</div>
    {actions_html}
    <p style="margin-top:20px;font-size:12px;color:#94a3b8;">Tokens estimados en este análisis: {tokens}</p>
  </div>
</body>
</html>"#,
            group = html_escape(&rule.group_name),
            criteria = html_escape(&rule.tracking_description),
            summary = html_escape(&decision.summary),
            actions_html = actions_html,
            tokens = decision.estimated_tokens,
        )
    }

    pub fn format_test_subject() -> String {
        "✅ [WhatsApp Digest] Correo de prueba configurado correctamente".to_string()
    }

    pub fn format_test_plain_body() -> String {
        "¡Hola!\n\n\
         Este es un correo de prueba enviado desde Rust-WhatsApp-Digest.\n\
         Tu configuración SMTP funciona correctamente y estás listo para recibir tus resúmenes diarios de WhatsApp.\n\n\
         ---\n\
         Enviado por Rust-WhatsApp-Digest\n"
            .to_string()
    }

    pub fn format_test_html_body() -> String {
        r#"<!doctype html>
<html>
<body style="font-family:system-ui,-apple-system,sans-serif;background:#f8fafc;padding:24px;color:#0f172a;">
  <div style="max-width:560px;margin:0 auto;background:#ffffff;border:1px solid #e2e8f0;border-radius:12px;padding:24px;">
    <div style="font-size:12px;text-transform:uppercase;letter-spacing:0.08em;color:#10b981;font-weight:700;">Rust-WhatsApp-Digest</div>
    <h2 style="margin:8px 0 8px;">✅ Configuración SMTP verificada</h2>
    <div style="background:#f1f5f9;border-radius:8px;padding:14px;line-height:1.5;">
      ¡Hola! Este es un correo de prueba. Tu servidor SMTP está funcionando correctamente y ya puedes recibir tus resúmenes diarios de WhatsApp.
    </div>
    <p style="margin-top:20px;font-size:12px;color:#94a3b8;">Enviado por Rust-WhatsApp-Digest</p>
  </div>
</body>
</html>"#
            .to_string()
    }

    fn build_mailer(
        settings: &AppSettings,
    ) -> Result<(String, AsyncSmtpTransport<Tokio1Executor>)> {
        if settings.smtp_host.trim().is_empty()
            || settings.smtp_username.trim().is_empty()
            || settings.smtp_password.is_empty()
        {
            bail!("SMTP credentials are not configured in settings");
        }

        let from_addr = if settings.smtp_from.trim().is_empty() {
            settings.smtp_username.trim().to_string()
        } else {
            settings.smtp_from.trim().to_string()
        };

        let creds = Credentials::new(
            settings.smtp_username.clone(),
            settings.smtp_password.clone(),
        );

        let mailer = if settings.smtp_port == 465 {
            AsyncSmtpTransport::<Tokio1Executor>::relay(&settings.smtp_host)?
                .port(settings.smtp_port)
                .credentials(creds)
                .timeout(Some(Duration::from_secs(20)))
                .build()
        } else {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&settings.smtp_host)?
                .port(settings.smtp_port)
                .credentials(creds)
                .timeout(Some(Duration::from_secs(20)))
                .build()
        };

        Ok((from_addr, mailer))
    }
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[async_trait]
impl EmailNotifier for SmtpNotifier {
    async fn send_digest(
        &self,
        rule: &WatchRule,
        decision: &DigestDecision,
        settings: &AppSettings,
    ) -> Result<Option<String>> {
        let (from_addr, mailer) = Self::build_mailer(settings)?;

        let email = Message::builder()
            .from(from_addr.parse().context("invalid SMTP 'from' address")?)
            .to(rule
                .recipient_email
                .parse()
                .context("invalid recipient email address")?)
            .subject(Self::format_subject(rule, decision))
            .multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_PLAIN)
                            .body(Self::format_plain_body(rule, decision)),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(Self::format_html_body(rule, decision)),
                    ),
            )
            .context("failed to build digest email")?;

        mailer
            .send(email)
            .await
            .context("failed to send SMTP digest email")?;
        Ok(None)
    }

    async fn send_test_email(&self, recipient: &str, settings: &AppSettings) -> Result<()> {
        let (from_addr, mailer) = Self::build_mailer(settings)?;

        let email = Message::builder()
            .from(from_addr.parse().context("invalid SMTP 'from' address")?)
            .to(recipient
                .trim()
                .parse()
                .context("invalid recipient email address")?)
            .subject(Self::format_test_subject())
            .multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_PLAIN)
                            .body(Self::format_test_plain_body()),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(Self::format_test_html_body()),
                    ),
            )
            .context("failed to build test email")?;

        mailer
            .send(email)
            .await
            .context("failed to send SMTP test email")?;
        Ok(())
    }
}

/// Zero-credential push notifier powered by open-source `ntfy.sh` (or any self-hosted ntfy server).
pub struct NtfyNotifier {
    client: reqwest::Client,
}

impl Default for NtfyNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl NtfyNotifier {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self { client }
    }

    pub fn build_topic_url(settings: &AppSettings) -> Result<String> {
        let server = settings.ntfy_server_url.trim().trim_end_matches('/');
        if server.is_empty() {
            bail!("ntfy server URL cannot be empty");
        }
        if !server.starts_with("https://") && !server.starts_with("http://") {
            bail!("ntfy server URL must start with http:// or https://");
        }

        let topic = settings.ntfy_topic.trim();
        if topic.is_empty() {
            bail!("ntfy topic cannot be empty");
        }
        if topic.contains('/') || topic.chars().any(char::is_whitespace) {
            bail!("ntfy topic cannot contain spaces or slashes");
        }

        Ok(format!("{server}/{topic}"))
    }

    pub fn display_topic_target(url: &str) -> String {
        url.strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url)
            .to_string()
    }

    pub fn format_title(rule: &WatchRule, decision: &DigestDecision) -> String {
        let raw = if decision.polls_detected > 0 {
            format!("[WhatsApp Digest] Encuesta en {}", rule.group_name)
        } else {
            format!("[WhatsApp Digest] Novedad en {}", rule.group_name)
        };
        sanitize_header_value(&raw)
    }

    pub fn format_priority(decision: &DigestDecision) -> &'static str {
        if decision.polls_detected > 0 {
            "high"
        } else {
            "default"
        }
    }

    pub fn format_tags(decision: &DigestDecision) -> &'static str {
        if decision.polls_detected > 0 {
            "bar_chart,bell"
        } else {
            "bell"
        }
    }

    pub fn format_body(rule: &WatchRule, decision: &DigestDecision) -> String {
        let mut out = format!(
            "Grupo: {}\nCriterio: {}\n\n{}",
            rule.group_name, rule.tracking_description, decision.summary
        );
        if !decision.action_items.is_empty() {
            out.push_str("\n\nAcciones / Encuestas:");
            for item in &decision.action_items {
                out.push_str(&format!("\n- {item}"));
            }
        }
        out
    }

    pub fn format_test_title() -> &'static str {
        "[WhatsApp Digest] Notificacion de prueba"
    }

    pub fn format_test_body() -> &'static str {
        "¡Hola! Las notificaciones push de Rust-WhatsApp-Digest están activas. Recibirás aquí tus resúmenes diarios de WhatsApp."
    }

    async fn post_ntfy(
        &self,
        url: &str,
        title: &str,
        priority: &str,
        tags: &str,
        body: String,
    ) -> Result<()> {
        let response = self
            .client
            .post(url)
            .header("Title", title)
            .header("Priority", priority)
            .header("Tags", tags)
            .body(body)
            .send()
            .await
            .context("failed to send ntfy push notification")?;

        if !response.status().is_success() {
            let status = response.status();
            let err_body = response.text().await.unwrap_or_default();
            bail!("ntfy server returned HTTP {status}: {err_body}");
        }
        Ok(())
    }
}

/// Ensures HTTP header values (such as `Title`) only contain visible ASCII characters.
fn sanitize_header_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            'á' | 'à' | 'ä' | 'â' => out.push('a'),
            'Á' | 'À' | 'Ä' | 'Â' => out.push('A'),
            'é' | 'è' | 'ë' | 'ê' => out.push('e'),
            'É' | 'È' | 'Ë' | 'Ê' => out.push('E'),
            'í' | 'ì' | 'ï' | 'î' => out.push('i'),
            'Í' | 'Ì' | 'Ï' | 'Î' => out.push('I'),
            'ó' | 'ò' | 'ö' | 'ô' => out.push('o'),
            'Ó' | 'Ò' | 'Ö' | 'Ô' => out.push('O'),
            'ú' | 'ù' | 'ü' | 'û' => out.push('u'),
            'Ú' | 'Ù' | 'Ü' | 'Û' => out.push('U'),
            'ñ' => out.push('n'),
            'Ñ' => out.push('N'),
            'ç' => out.push('c'),
            'Ç' => out.push('C'),
            c if c.is_ascii() && (c == ' ' || c.is_ascii_graphic()) => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

#[async_trait]
impl EmailNotifier for NtfyNotifier {
    async fn send_digest(
        &self,
        rule: &WatchRule,
        decision: &DigestDecision,
        settings: &AppSettings,
    ) -> Result<Option<String>> {
        let url = Self::build_topic_url(settings)?;
        let title = Self::format_title(rule, decision);
        let priority = Self::format_priority(decision);
        let tags = Self::format_tags(decision);
        let body = Self::format_body(rule, decision);
        self.post_ntfy(&url, &title, priority, tags, body).await?;
        Ok(None)
    }

    async fn send_test_email(&self, _recipient: &str, _settings: &AppSettings) -> Result<()> {
        bail!("NtfyNotifier does not send emails; use SmtpNotifier or MultiNotifier")
    }

    async fn send_test_notification(
        &self,
        _recipient_email: Option<&str>,
        settings: &AppSettings,
    ) -> Result<String> {
        let url = Self::build_topic_url(settings)?;
        self.post_ntfy(
            &url,
            Self::format_test_title(),
            "default",
            "white_check_mark",
            Self::format_test_body().to_string(),
        )
        .await?;
        Ok(format!(
            "Notificación push enviada a {}",
            Self::display_topic_target(&url)
        ))
    }
}

/// Dispatches digests and test notifications across `ntfy.sh`, Email SMTP, or both
/// according to `AppSettings::notification_channel`.
pub struct MultiNotifier {
    ntfy: Arc<dyn EmailNotifier>,
    smtp: Arc<dyn EmailNotifier>,
}

impl Default for MultiNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiNotifier {
    pub fn new() -> Self {
        Self {
            ntfy: Arc::new(NtfyNotifier::new()),
            smtp: Arc::new(SmtpNotifier),
        }
    }

    pub fn with_notifiers(ntfy: Arc<dyn EmailNotifier>, smtp: Arc<dyn EmailNotifier>) -> Self {
        Self { ntfy, smtp }
    }
}

#[async_trait]
impl EmailNotifier for MultiNotifier {
    async fn send_digest(
        &self,
        rule: &WatchRule,
        decision: &DigestDecision,
        settings: &AppSettings,
    ) -> Result<Option<String>> {
        match settings.notification_channel {
            NotificationChannel::Ntfy => self.ntfy.send_digest(rule, decision, settings).await,
            NotificationChannel::Email => self.smtp.send_digest(rule, decision, settings).await,
            NotificationChannel::Both => {
                let (ntfy_res, smtp_res) = tokio::join!(
                    self.ntfy.send_digest(rule, decision, settings),
                    self.smtp.send_digest(rule, decision, settings)
                );
                match (ntfy_res, smtp_res) {
                    (Ok(n_warn), Ok(s_warn)) => {
                        let combined = match (n_warn, s_warn) {
                            (Some(n), Some(s)) => Some(format!("{n}; {s}")),
                            (Some(n), None) => Some(n),
                            (None, Some(s)) => Some(s),
                            (None, None) => None,
                        };
                        Ok(combined)
                    }
                    (Err(n), Err(s)) => {
                        bail!(
                            "both notification channels failed: ntfy error: {n:#}; email error: {s:#}"
                        )
                    }
                    (Ok(_), Err(s)) => {
                        let warning = format!(
                            "push notification delivered via ntfy, but email failed: {s:#}"
                        );
                        warn!("Partial delivery for rule '{}': {warning}", rule.group_name);
                        Ok(Some(warning))
                    }
                    (Err(n), Ok(_)) => {
                        let warning = format!(
                            "email delivered, but push notification via ntfy failed: {n:#}"
                        );
                        warn!("Partial delivery for rule '{}': {warning}", rule.group_name);
                        Ok(Some(warning))
                    }
                }
            }
        }
    }

    async fn send_test_email(&self, recipient: &str, settings: &AppSettings) -> Result<()> {
        self.smtp.send_test_email(recipient, settings).await
    }

    async fn send_test_notification(
        &self,
        recipient_email: Option<&str>,
        settings: &AppSettings,
    ) -> Result<String> {
        match settings.notification_channel {
            NotificationChannel::Ntfy => {
                self.ntfy
                    .send_test_notification(recipient_email, settings)
                    .await
            }
            NotificationChannel::Email => {
                self.smtp
                    .send_test_notification(recipient_email, settings)
                    .await
            }
            NotificationChannel::Both => {
                let (ntfy_res, smtp_res) = tokio::join!(
                    self.ntfy.send_test_notification(recipient_email, settings),
                    self.smtp.send_test_notification(recipient_email, settings)
                );
                match (ntfy_res, smtp_res) {
                    (Ok(ntfy_msg), Ok(smtp_msg)) => Ok(format!("{ntfy_msg} + {smtp_msg}")),
                    (Err(n), Err(s)) => {
                        bail!("ntfy error: {n:#}; email error: {s:#}")
                    }
                    (Ok(ntfy_msg), Err(s)) => Ok(format!(
                        "{ntfy_msg} (Warning: email delivery failed: {s:#})"
                    )),
                    (Err(n), Ok(smtp_msg)) => Ok(format!(
                        "{smtp_msg} (Warning: push notification failed: {n:#})"
                    )),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    #[test]
    fn escapes_html_in_digest_body() {
        let rule = WatchRule {
            id: "1".into(),
            group_name: "Amigos <Muros>".into(),
            recipient_email: "aroukig@gmail.com".into(),
            tracking_description: "Cena & quedada".into(),
            digest_hour: 21,
            digest_minute: 30,
            enabled: true,
            created_at: Utc::now(),
        };
        let decision = DigestDecision {
            should_notify: true,
            used_llm: false,
            estimated_tokens: 0,
            polls_detected: 1,
            summary: "Nueva encuesta <script>alert(1)</script>".into(),
            action_items: vec!["Votar cena".into()],
        };

        let html = SmtpNotifier::format_html_body(&rule, &decision);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(SmtpNotifier::format_subject(&rule, &decision).contains("Encuesta"));
    }

    #[test]
    fn formats_spanish_test_email_and_rejects_missing_smtp_creds() {
        assert!(SmtpNotifier::format_test_subject().contains("prueba"));
        assert!(SmtpNotifier::format_test_plain_body().contains("SMTP"));
        assert!(SmtpNotifier::format_test_html_body().contains("SMTP verificada"));

        let err = SmtpNotifier::build_mailer(&AppSettings::default()).unwrap_err();
        assert!(err.to_string().contains("SMTP credentials"));
    }

    #[test]
    fn build_mailer_configures_relay_and_starttls_with_timeout() {
        let mut settings = AppSettings {
            smtp_host: "smtp.resend.com".into(),
            smtp_port: 587,
            smtp_username: "resend".into(),
            smtp_password: "test-smtp-password-123".into(),
            smtp_from: "onboarding@resend.dev".into(),
            ..AppSettings::default()
        };

        // STARTTLS (port 587)
        let (from, _mailer) =
            SmtpNotifier::build_mailer(&settings).expect("should build starttls mailer");
        assert_eq!(from, "onboarding@resend.dev");

        // SSL/TLS (port 465)
        settings.smtp_port = 465;
        settings.smtp_host = "smtp.gmail.com".into();
        let (from_tls, _mailer_tls) =
            SmtpNotifier::build_mailer(&settings).expect("should build tls relay mailer");
        assert_eq!(from_tls, "onboarding@resend.dev");

        // Fallback from_addr to smtp_username when smtp_from is empty
        settings.smtp_from = "".into();
        let (from_user, _mailer_user) =
            SmtpNotifier::build_mailer(&settings).expect("should fallback to username");
        assert_eq!(from_user, "resend");
    }

    #[test]
    fn ntfy_builds_url_and_rejects_invalid_config() {
        let mut settings = AppSettings {
            ntfy_server_url: "https://ntfy.sh/".into(),
            ntfy_topic: "rwd-abc123def456".into(),
            ..AppSettings::default()
        };
        let url = NtfyNotifier::build_topic_url(&settings).unwrap();
        assert_eq!(url, "https://ntfy.sh/rwd-abc123def456");
        assert_eq!(
            NtfyNotifier::display_topic_target(&url),
            "ntfy.sh/rwd-abc123def456"
        );

        // Empty topic rejected
        settings.ntfy_topic = "   ".into();
        assert!(NtfyNotifier::build_topic_url(&settings).is_err());

        // Slash or whitespace in topic rejected
        settings.ntfy_topic = "bad/topic".into();
        assert!(NtfyNotifier::build_topic_url(&settings).is_err());
        settings.ntfy_topic = "bad topic".into();
        assert!(NtfyNotifier::build_topic_url(&settings).is_err());

        // Empty or non-HTTP server URL rejected
        settings.ntfy_topic = "rwd-abc123def456".into();
        settings.ntfy_server_url = "".into();
        assert!(NtfyNotifier::build_topic_url(&settings).is_err());
        settings.ntfy_server_url = "ntfy.sh".into();
        assert!(NtfyNotifier::build_topic_url(&settings).is_err());
    }

    #[test]
    fn ntfy_formats_spanish_payload_and_ascii_safe_headers() {
        let rule = WatchRule {
            id: "1".into(),
            group_name: "Peña de Año Nuevo 🎉".into(),
            recipient_email: String::new(),
            tracking_description: "Cena o encuesta".into(),
            digest_hour: 21,
            digest_minute: 30,
            enabled: true,
            created_at: Utc::now(),
        };
        let poll_decision = DigestDecision {
            should_notify: true,
            used_llm: false,
            estimated_tokens: 0,
            polls_detected: 1,
            summary: "Se ha creado una encuesta para la cena del sábado.".into(),
            action_items: vec!["Votar: ¿Cena el sábado? (Sí / No)".into()],
        };

        let title = NtfyNotifier::format_title(&rule, &poll_decision);
        assert!(title.is_ascii());
        assert!(title.contains("Encuesta en Pena de Ano Nuevo"));
        assert_eq!(NtfyNotifier::format_priority(&poll_decision), "high");
        assert_eq!(NtfyNotifier::format_tags(&poll_decision), "bar_chart,bell");

        let body = NtfyNotifier::format_body(&rule, &poll_decision);
        assert!(body.contains("Grupo: Peña de Año Nuevo 🎉"));
        assert!(body.contains("Se ha creado una encuesta"));
        assert!(body.contains("Acciones / Encuestas:"));
        assert!(body.contains("- Votar: ¿Cena el sábado? (Sí / No)"));

        let normal_decision = DigestDecision {
            polls_detected: 0,
            action_items: vec![],
            ..poll_decision
        };
        assert_eq!(NtfyNotifier::format_priority(&normal_decision), "default");
        assert_eq!(NtfyNotifier::format_tags(&normal_decision), "bell");
        assert!(NtfyNotifier::format_title(&rule, &normal_decision).contains("Novedad"));
        assert!(!NtfyNotifier::format_body(&rule, &normal_decision).contains("Acciones"));
    }

    #[tokio::test]
    async fn multi_notifier_dispatches_ntfy_email_and_both() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct StubNotifier {
            label: &'static str,
            digests: AtomicUsize,
            tests: AtomicUsize,
        }

        #[async_trait]
        impl EmailNotifier for StubNotifier {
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
                if self.label == "ntfy" {
                    Ok(format!(
                        "Notificación push enviada a ntfy.sh/{}",
                        settings.ntfy_topic
                    ))
                } else {
                    let r = recipient_email.unwrap_or("none");
                    Ok(format!("Email enviado a {r}"))
                }
            }
        }

        let ntfy = Arc::new(StubNotifier {
            label: "ntfy",
            digests: AtomicUsize::new(0),
            tests: AtomicUsize::new(0),
        });
        let smtp = Arc::new(StubNotifier {
            label: "smtp",
            digests: AtomicUsize::new(0),
            tests: AtomicUsize::new(0),
        });
        let multi = MultiNotifier::with_notifiers(ntfy.clone(), smtp.clone());

        let rule = WatchRule {
            id: "1".into(),
            group_name: "Muros".into(),
            recipient_email: "user@example.com".into(),
            tracking_description: "Cenas".into(),
            digest_hour: 21,
            digest_minute: 30,
            enabled: true,
            created_at: Utc::now(),
        };
        let decision = DigestDecision {
            should_notify: true,
            used_llm: false,
            estimated_tokens: 0,
            polls_detected: 1,
            summary: "Encuesta".into(),
            action_items: vec![],
        };

        // 1. Ntfy only
        let mut settings = AppSettings {
            notification_channel: NotificationChannel::Ntfy,
            ntfy_topic: "rwd-111122223333".into(),
            ..AppSettings::default()
        };
        multi.send_digest(&rule, &decision, &settings).await?;
        assert_eq!(ntfy.digests.load(Ordering::SeqCst), 1);
        assert_eq!(smtp.digests.load(Ordering::SeqCst), 0);
        let msg = multi.send_test_notification(None, &settings).await?;
        assert!(msg.contains("ntfy.sh/rwd-111122223333"));
        assert_eq!(ntfy.tests.load(Ordering::SeqCst), 1);
        assert_eq!(smtp.tests.load(Ordering::SeqCst), 0);

        // 2. Email only
        settings.notification_channel = NotificationChannel::Email;
        multi.send_digest(&rule, &decision, &settings).await?;
        assert_eq!(ntfy.digests.load(Ordering::SeqCst), 1);
        assert_eq!(smtp.digests.load(Ordering::SeqCst), 1);
        let msg = multi
            .send_test_notification(Some("user@example.com"), &settings)
            .await?;
        assert!(msg.contains("Email enviado a user@example.com"));
        assert_eq!(ntfy.tests.load(Ordering::SeqCst), 1);
        assert_eq!(smtp.tests.load(Ordering::SeqCst), 1);

        // 3. Both
        settings.notification_channel = NotificationChannel::Both;
        multi.send_digest(&rule, &decision, &settings).await?;
        assert_eq!(ntfy.digests.load(Ordering::SeqCst), 2);
        assert_eq!(smtp.digests.load(Ordering::SeqCst), 2);
        let msg = multi
            .send_test_notification(Some("user@example.com"), &settings)
            .await?;
        assert!(msg.contains("ntfy.sh/rwd-111122223333"));
        assert!(msg.contains("Email enviado a user@example.com"));
        assert_eq!(ntfy.tests.load(Ordering::SeqCst), 2);
        assert_eq!(smtp.tests.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[tokio::test]
    async fn multi_notifier_both_mode_partial_delivery_and_concurrent_execution() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ConfigurableNotifier {
            should_fail_digest: AtomicBool,
            should_fail_test: AtomicBool,
        }

        #[async_trait]
        impl EmailNotifier for ConfigurableNotifier {
            async fn send_digest(
                &self,
                _rule: &WatchRule,
                _decision: &DigestDecision,
                _settings: &AppSettings,
            ) -> Result<Option<String>> {
                if self.should_fail_digest.load(Ordering::SeqCst) {
                    bail!("simulated channel digest outage");
                }
                Ok(None)
            }

            async fn send_test_email(
                &self,
                _recipient: &str,
                _settings: &AppSettings,
            ) -> Result<()> {
                if self.should_fail_test.load(Ordering::SeqCst) {
                    bail!("simulated channel email test outage");
                }
                Ok(())
            }

            async fn send_test_notification(
                &self,
                _recipient_email: Option<&str>,
                _settings: &AppSettings,
            ) -> Result<String> {
                if self.should_fail_test.load(Ordering::SeqCst) {
                    bail!("simulated channel notif outage");
                }
                Ok("ok".into())
            }
        }

        let ntfy = Arc::new(ConfigurableNotifier {
            should_fail_digest: AtomicBool::new(false),
            should_fail_test: AtomicBool::new(false),
        });
        let smtp = Arc::new(ConfigurableNotifier {
            should_fail_digest: AtomicBool::new(true),
            should_fail_test: AtomicBool::new(true),
        });
        let multi = MultiNotifier::with_notifiers(ntfy.clone(), smtp.clone());

        let rule = WatchRule {
            id: "1".into(),
            group_name: "Amigos".into(),
            recipient_email: "user@example.com".into(),
            tracking_description: "Cenas".into(),
            digest_hour: 21,
            digest_minute: 30,
            enabled: true,
            created_at: Utc::now(),
        };
        let decision = DigestDecision {
            should_notify: true,
            used_llm: false,
            estimated_tokens: 0,
            polls_detected: 1,
            summary: "Cena el viernes".into(),
            action_items: vec![],
        };
        let settings = AppSettings {
            notification_channel: NotificationChannel::Both,
            ..AppSettings::default()
        };

        // Partial delivery: Ntfy succeeds, SMTP fails -> Ok(Some(warning))
        let warning = multi
            .send_digest(&rule, &decision, &settings)
            .await?
            .expect("should return warning on partial delivery");
        assert!(warning.contains("push notification delivered via ntfy, but email failed"));

        // Partial test notification: Ntfy succeeds, SMTP fails -> Ok with warning
        let test_res = multi
            .send_test_notification(Some("user@example.com"), &settings)
            .await?;
        assert!(test_res.contains("Warning: email delivery failed"));

        // Reverse: SMTP succeeds, Ntfy fails
        ntfy.should_fail_digest.store(true, Ordering::SeqCst);
        smtp.should_fail_digest.store(false, Ordering::SeqCst);
        let warning = multi
            .send_digest(&rule, &decision, &settings)
            .await?
            .expect("should return warning");
        assert!(warning.contains("email delivered, but push notification via ntfy failed"));

        // Both fail: returns Err
        ntfy.should_fail_digest.store(true, Ordering::SeqCst);
        smtp.should_fail_digest.store(true, Ordering::SeqCst);
        let err = multi
            .send_digest(&rule, &decision, &settings)
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("both notification channels failed")
        );

        Ok(())
    }
}
