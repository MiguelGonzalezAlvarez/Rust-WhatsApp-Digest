use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use lettre::message::{MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::models::{AppSettings, DigestDecision, WatchRule};

#[async_trait]
pub trait EmailNotifier: Send + Sync {
    async fn send_digest(
        &self,
        rule: &WatchRule,
        decision: &DigestDecision,
        settings: &AppSettings,
    ) -> Result<()>;

    async fn send_test_email(&self, recipient: &str, settings: &AppSettings) -> Result<()>;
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
                .build()
        } else {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&settings.smtp_host)?
                .port(settings.smtp_port)
                .credentials(creds)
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
    ) -> Result<()> {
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
        Ok(())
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
}
