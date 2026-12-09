use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use tracing::warn;

use crate::filter::FilteredBatch;
use crate::models::{AppSettings, DigestDecision, LlmProviderKind, WatchRule};

#[async_trait]
pub trait DigestAnalyzer: Send + Sync {
    async fn analyze(
        &self,
        rule: &WatchRule,
        batch: &FilteredBatch,
        settings: &AppSettings,
    ) -> Result<DigestDecision>;
}

pub struct SmartAnalyzer {
    http: reqwest::Client,
}

impl Default for SmartAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl SmartAnalyzer {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self { http }
    }

    fn build_poll_action_items(batch: &FilteredBatch) -> Vec<String> {
        batch
            .polls
            .iter()
            .map(|p| {
                if p.options.is_empty() {
                    format!("Encuesta de {}: {}", p.sender, p.question)
                } else {
                    format!(
                        "Encuesta de {}: {} (Opciones: {})",
                        p.sender,
                        p.question,
                        p.options.join(" / ")
                    )
                }
            })
            .collect()
    }

    fn build_prompt(rule: &WatchRule, batch: &FilteredBatch) -> String {
        format!(
            "Eres un filtro estricto de mensajes de WhatsApp.\n\
             Grupo: \"{group}\"\n\
             Qué quiere detectar el usuario: \"{desc}\"\n\n\
             Mensajes filtrados de las últimas 24h:\n\
             {transcript}\n\n\
             Devuelve ÚNICAMENTE un JSON válido con esta forma exacta:\n\
             {{\"should_notify\": boolean, \"summary\": \"resumen breve en español (máx 3 frases)\", \"action_items\": [\"acción concreta si tiene que votar o confirmar algo\"]}}\n\
             Si NO hay nada relevante respecto a lo que pidió el usuario, devuelve should_notify=false y action_items=[].",
            group = rule.group_name,
            desc = rule.tracking_description,
            transcript = batch.compact_transcript,
        )
    }

    async fn call_gemini(&self, prompt: &str, settings: &AppSettings) -> Result<LlmJsonResponse> {
        let model = if settings.llm_model.trim().is_empty() {
            "gemini-2.5-flash"
        } else {
            settings.llm_model.trim()
        };
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
        );

        let body = serde_json::json!({
            "contents": [{ "parts": [{ "text": prompt }] }],
            "generationConfig": {
                "temperature": 0.1,
                "maxOutputTokens": 256,
                "responseMimeType": "application/json"
            }
        });

        let resp = self
            .http
            .post(url)
            .header("x-goog-api-key", &settings.llm_api_key)
            .json(&body)
            .send()
            .await
            .context("Gemini API request failed")?
            .error_for_status()
            .context("Gemini API returned error status")?;

        let raw: serde_json::Value = resp.json().await.context("invalid Gemini JSON response")?;
        let text = raw["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .context("missing text in Gemini candidate")?;

        parse_llm_json(text)
    }

    async fn call_openai_compatible(
        &self,
        prompt: &str,
        settings: &AppSettings,
    ) -> Result<LlmJsonResponse> {
        let base = settings.llm_base_url.trim().trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        let model = if settings.llm_model.trim().is_empty() {
            "llama3.2"
        } else {
            settings.llm_model.trim()
        };

        let body = serde_json::json!({
            "model": model,
            "temperature": 0.1,
            "response_format": { "type": "json_object" },
            "messages": [
                { "role": "user", "content": prompt }
            ]
        });

        let mut req = self.http.post(url).json(&body);
        if !settings.llm_api_key.trim().is_empty() {
            req = req.bearer_auth(settings.llm_api_key.trim());
        }

        let resp = req
            .send()
            .await
            .context("OpenAI-compatible request failed")?
            .error_for_status()
            .context("OpenAI-compatible endpoint returned error status")?;

        let raw: serde_json::Value = resp.json().await?;
        let text = raw["choices"][0]["message"]["content"]
            .as_str()
            .context("missing content in chat completion")?;

        parse_llm_json(text)
    }
}

#[derive(Debug, Deserialize)]
struct LlmJsonResponse {
    should_notify: bool,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    action_items: Vec<String>,
}

fn parse_llm_json(raw: &str) -> Result<LlmJsonResponse> {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed);
    let cleaned = without_prefix
        .strip_suffix("```")
        .unwrap_or(without_prefix)
        .trim();
    serde_json::from_str::<LlmJsonResponse>(cleaned).context("failed to parse LLM JSON decision")
}

#[async_trait]
impl DigestAnalyzer for SmartAnalyzer {
    async fn analyze(
        &self,
        rule: &WatchRule,
        batch: &FilteredBatch,
        settings: &AppSettings,
    ) -> Result<DigestDecision> {
        // Zero-token fast path 1: nothing relevant at all
        if batch.is_empty() {
            return Ok(DigestDecision {
                should_notify: false,
                used_llm: false,
                estimated_tokens: 0,
                polls_detected: 0,
                summary: "Sin actividad relevante en las últimas 24 horas.".to_string(),
                action_items: vec![],
            });
        }

        let poll_items = Self::build_poll_action_items(batch);

        // Zero-token fast path 2: polls detected and no extra conversation, or PollsOnly mode
        if batch.compact_transcript.is_empty()
            || settings.llm_provider == LlmProviderKind::PollsOnly
        {
            let should_notify = !poll_items.is_empty();
            let summary = if should_notify {
                format!(
                    "Se detectaron {} encuesta(s) nueva(s) en \"{}\".",
                    poll_items.len(),
                    rule.group_name
                )
            } else {
                "Sin encuestas nuevas (modo solo encuestas / 0 tokens).".to_string()
            };
            return Ok(DigestDecision {
                should_notify,
                used_llm: false,
                estimated_tokens: 0,
                polls_detected: poll_items.len(),
                summary,
                action_items: poll_items,
            });
        }

        // If Gemini is selected without an API key, degrade gracefully to 0-token poll detection
        if settings.llm_provider == LlmProviderKind::GeminiFlash
            && settings.llm_api_key.trim().is_empty()
        {
            let should_notify = !poll_items.is_empty();
            return Ok(DigestDecision {
                should_notify,
                used_llm: false,
                estimated_tokens: 0,
                polls_detected: poll_items.len(),
                summary: if should_notify {
                    format!(
                        "Encuesta(s) detectada(s) en \"{}\" (sin clave API de IA configurada).",
                        rule.group_name
                    )
                } else {
                    "Sin clave API de IA configurada; solo se evaluaron encuestas nativas."
                        .to_string()
                },
                action_items: poll_items,
            });
        }

        let prompt = Self::build_prompt(rule, batch);
        let llm_result = match settings.llm_provider {
            LlmProviderKind::GeminiFlash => self.call_gemini(&prompt, settings).await,
            LlmProviderKind::OpenAiCompatible => {
                self.call_openai_compatible(&prompt, settings).await
            }
            LlmProviderKind::PollsOnly => unreachable!(),
        };

        match llm_result {
            Ok(parsed) => {
                let mut action_items = poll_items.clone();
                action_items.extend(parsed.action_items);
                // Native polls ALWAYS force notification even if the LLM misses them
                let should_notify = parsed.should_notify || !poll_items.is_empty();
                Ok(DigestDecision {
                    should_notify,
                    used_llm: true,
                    estimated_tokens: batch.estimated_tokens,
                    polls_detected: poll_items.len(),
                    summary: if parsed.summary.is_empty() && !poll_items.is_empty() {
                        format!("Encuesta detectada en \"{}\".", rule.group_name)
                    } else {
                        parsed.summary
                    },
                    action_items,
                })
            }
            Err(err) => {
                if poll_items.is_empty() {
                    // Propagate transient LLM errors so the daily scheduler can retry later
                    return Err(err.context("LLM analysis failed with no native polls to deliver"));
                }
                warn!("LLM analysis failed, delivering native polls only: {err:#}");
                Ok(DigestDecision {
                    should_notify: true,
                    used_llm: false,
                    estimated_tokens: 0,
                    polls_detected: poll_items.len(),
                    summary: format!(
                        "Encuesta detectada en \"{}\" (fallo temporal de IA).",
                        rule.group_name
                    ),
                    action_items: poll_items,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::filter::PollSummary;

    fn sample_rule() -> WatchRule {
        WatchRule {
            id: "r1".into(),
            group_name: "Amigos de Muros".into(),
            recipient_email: "aroukig@gmail.com".into(),
            tracking_description: "Cena o quedada para votar".into(),
            digest_hour: 21,
            digest_minute: 30,
            enabled: true,
            created_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn empty_batch_uses_zero_tokens_and_does_not_notify() -> Result<()> {
        let analyzer = SmartAnalyzer::new();
        let batch = FilteredBatch {
            total_raw_messages: 5,
            dropped_noise_messages: 5,
            polls: vec![],
            compact_transcript: String::new(),
            estimated_tokens: 0,
        };
        let decision = analyzer
            .analyze(&sample_rule(), &batch, &AppSettings::default())
            .await?;
        assert!(!decision.should_notify);
        assert!(!decision.used_llm);
        assert_eq!(decision.estimated_tokens, 0);
        Ok(())
    }

    #[tokio::test]
    async fn poll_only_batch_notifies_at_zero_tokens() -> Result<()> {
        let analyzer = SmartAnalyzer::new();
        let batch = FilteredBatch {
            total_raw_messages: 1,
            dropped_noise_messages: 0,
            polls: vec![PollSummary {
                sender: "Miguel".into(),
                question: "¿Cena sábado en Muros?".into(),
                options: vec!["Voy".into(), "No puedo".into()],
            }],
            compact_transcript: String::new(),
            estimated_tokens: 0,
        };
        let decision = analyzer
            .analyze(&sample_rule(), &batch, &AppSettings::default())
            .await?;
        assert!(decision.should_notify);
        assert!(!decision.used_llm);
        assert_eq!(decision.estimated_tokens, 0);
        assert_eq!(decision.polls_detected, 1);
        Ok(())
    }

    #[test]
    fn parses_fenced_llm_json() -> Result<()> {
        let parsed = parse_llm_json(
            "```json\n{\"should_notify\":true,\"summary\":\"Quedada el viernes\",\"action_items\":[\"Votar asistencia\"]}\n```",
        )?;
        assert!(parsed.should_notify);
        assert_eq!(parsed.action_items.len(), 1);
        Ok(())
    }
}
