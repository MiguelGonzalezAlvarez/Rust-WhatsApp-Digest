# Rust-WhatsApp-Digest 🦀📩

Aplicación ligera en **Rust** que funciona en segundo plano para vigilar tus grupos de WhatsApp, filtrar ruido localmente (**0 tokens** en días tranquilos), detectar encuestas nativas automáticamente y enviarte un correo diario **solo cuando haya una cena, quedada o algo importante que encaje con tu criterio**.

Diseñada como un proyecto open-source operado bajo el enfoque de **AI Software Factory** (ciclo de 6 etapas, contexto compartido, revisión independiente e infraestructura de aprendizaje continuo).

---

## ✨ Características Principales

- **Flujo en 3 pasos:** Introduce el nombre del grupo, tu correo de destino y una breve descripción de qué quieres detectar → escanea el QR estilo WhatsApp Web → olvídate.
- **Consumo mínimo de tokens (Zero-Token Pre-Filter):**
  - Los días sin actividad o solo con ruido (*"jaja"*, *"ok"*, stickers, emojis) terminan en local con **0 tokens**.
  - Las **encuestas nativas de WhatsApp** se detectan directamente por protocolo sin gastar IA.
  - Solo si hay conversación real se envía una transcripción compactada a un modelo ligero (**Gemini Flash**, **Ollama local** o cualquier endpoint compatible con OpenAI).
- **100% Rust nativo:** Basado en `whatsapp-rust` (protocolo Multi-Device cifrado de extremo a extremo) + SQLite integrado + envío SMTP con `lettre`. Sin Electron ni navegador oculto.
- **Privacidad local:** Solo guarda mensajes de los grupos que tú hayas configurado explícitamente.
- **Listo para crecer:** Núcleo desacoplado (`crates/core`) preparado para futuras versiones móviles (UniFFI / Tauri Mobile) y despliegue 24/7 en servidor con `Docker` (`--server --no-browser`).

---

## 🏗️ Arquitectura del Workspace

```text
Rust-WhatsApp-Digest/
├── crates/
│   ├── core/          # Lógica pura en Rust (SQLite, filtro 0-tokens, IA, SMTP, whatsapp-rust, scheduler)
│   └── app/           # Binario de escritorio/servidor + UI web local con QR en vivo
├── .factory/          # AI Software Factory (manual de 6 etapas, ADRs, learnings, prompts por rol, gates)
├── .github/           # CI en Rust + templates de Intake y Review
├── AGENTS.md          # Contexto compartido y reglas para agentes autónomos
├── Dockerfile         # Contenedor listo para despliegue 24/7 en VPS/Cloud
└── docker-compose.yml
```

---

## 🚀 Inicio Rápido (PC en segundo plano)

### Requisitos
- [Rust (stable)](https://rustup.rs/)

### Ejecutar localmente
```bash
cargo run --release --bin whatsapp-digest
```
Se abrirá automáticamente el panel en `http://127.0.0.1:3742`:
1. Añade tus grupos (por ejemplo, `"Amigos de Muros"`, `"Iturraldes House Festival"`), tu correo y qué quieres que detecte.
2. Configura tu SMTP (por ejemplo, Gmail con *Contraseña de aplicación*) y opcionalmente tu API Key de Gemini Flash (o deja el modo *Solo encuestas* a 0 tokens).
3. Escanea el QR desde **WhatsApp → Dispositivos vinculados**.

### Modo demonio silencioso (sin abrir navegador)
```bash
cargo run --release --bin whatsapp-digest -- --no-browser
```

### Modo servidor 24/7 con Docker (a futuro)
```bash
docker compose up -d
```

---

## 🏭 AI Software Factory

Este repositorio implementa el modelo de **AI Software Factory** (automatización por etapas + infraestructura de aprendizaje):

1. **Intake (`stage:intake`)**: Toda mejora o bug entra como GitHub Issue estructurado con criterios de aceptación.
2. **Triage (`stage:triage`)**: Clasificación, impacto/esfuerzo y detección de contexto faltante (`.factory/prompts/triage.md`).
3. **Planning (`stage:planning`)**: Plan concreto de archivos, impacto en tokens y pruebas (`.factory/prompts/planner.md`).
4. **Building (`stage:building`)**: Implementación en rama y paso obligatorio por `.factory/scripts/factory-check.sh` (`cargo fmt`, `clippy -D warnings`, `cargo test`).
5. **Review (`stage:review`)**: Revisión por un agente **independiente** al autor (`.factory/prompts/reviewer.md`).
6. **Done (`stage:done`)**: Merge humano y registro de aprendizajes en `.factory/LEARNINGS.md`.

---

## ⚠️ Aviso

Este proyecto utiliza `whatsapp-rust`, una implementación comunitaria no oficial del protocolo WhatsApp Web. No está afiliado con WhatsApp ni Meta. Úsalo de forma responsable en modo lectura pasiva.
