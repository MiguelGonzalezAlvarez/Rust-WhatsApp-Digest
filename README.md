# Rust-WhatsApp-Digest 🦀📩

Aplicación ligera en **Rust** que funciona en segundo plano para vigilar tus grupos de WhatsApp, filtrar ruido localmente (**0 tokens** en días tranquilos), detectar encuestas nativas automáticamente y avisarte (**push gratis con `ntfy.sh` sin configurar nada** o por email SMTP) **solo cuando haya una cena, quedada o algo importante que encaje con tu criterio**.

Diseñada como un proyecto open-source operado bajo el enfoque de **AI Software Factory** (ciclo de 6 etapas, contexto compartido, revisión independiente e infraestructura de aprendizaje continuo).

---

## ✨ Características Principales

- **Notificaciones listas en 10 segundos (`ntfy.sh` gratis por defecto):** No necesitas contraseñas ni cuentas. Cada instalación genera automáticamente un topic privado (`rwd-...`) en [`ntfy.sh`](https://ntfy.sh/) para recibir alertas push al instante en móvil o PC.
- **Email SMTP opcional con presets gratuitos:** Si prefieres correo electrónico (o **Ambos**: push + email), incluye botones de 1 clic para **Brevo** (300 emails/día gratis), **Resend** (3.000/mes gratis), **Gmail** (App Password) o cualquier servidor SMTP personalizado.
- **Flujo en 4 pasos:** Añade un grupo y qué quieres detectar → escanea el QR de WhatsApp → elige push `ntfy.sh` o email SMTP e IA → simula una encuesta real o deja el repaso diario automático.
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
1. Añade tus grupos (con los accesos rápidos o escribiendo el nombre exacto) y qué quieres que detecte. El correo destino es **opcional** si usas las notificaciones push gratuitas de `ntfy.sh`.
2. Escanea el QR desde **WhatsApp → Dispositivos vinculados**.
3. En **Paso 3 (Notificaciones e IA)**, abre tu enlace privado `https://ntfy.sh/<tu-topic>` en el móvil o navegador y pulsa **Probar notificación ahora** — o elige **Email SMTP** (con presets de 1 clic para Brevo, Resend o Gmail) o **Ambos**.
4. Verifica el flujo en un clic con los botones de **Simular encuesta** o **Ejecutar repaso de últimas 24h**.

### ⚡ Prueba tu primera notificación en 30 segundos (cero contraseñas)
1. **Abre tu canal privado `ntfy.sh` (Paso 3):** la app genera automáticamente un topic único (`rwd-...`) al iniciar. Haz clic en el enlace `https://ntfy.sh/<tu-topic>` (en tu navegador o en la app móvil gratuita de `ntfy`) y pulsa **Probar notificación ahora**.
2. **Simula una encuesta real (Paso 4):** añade un grupo en el Paso 1 (sin necesidad de escribir correo) y pulsa **Simular encuesta (solo vista)** para comprobar la detección a **0 tokens**, o **Simular encuesta y enviar alerta real** para recibir el aviso de prueba al instante.

### 📧 ¿Prefieres recibirlo por Email (gratis)?
En el **Paso 3**, cambia el canal a **Email gratuito (Brevo / Resend) o Gmail SMTP** (o **Ambos**) y usa uno de los presets de 1 clic:
- **Brevo (300 emails/día gratis):** `smtp-relay.brevo.com`, puerto `587`.
- **Resend (3.000/mes gratis):** `smtp.resend.com`, puerto `587`, usuario `resend`.
- **Gmail (Contraseña de aplicación):** `smtp.gmail.com`, puerto `587` (crea una clave de 16 letras en `myaccount.google.com/apppasswords`).
- **SMTP personalizado:** cualquier servidor compatible con STARTTLS.

### Modo demonio silencioso (sin abrir navegador)
```bash
cargo run --release --bin whatsapp-digest -- --no-browser
```

### Modo servidor 24/7 con Docker y variables de entorno SMTP
```bash
docker compose up -d
```
Para despliegues 24/7 en servidor (VPS / Docker), puedes definir credenciales SMTP a nivel de servidor mediante variables de entorno; se usan automáticamente como respaldo si los campos SMTP en la base de datos están vacíos:
- `RWD_SMTP_HOST` (ej. `smtp-relay.brevo.com` o `smtp.resend.com`)
- `RWD_SMTP_PORT` (ej. `587`)
- `RWD_SMTP_USERNAME`
- `RWD_SMTP_PASSWORD`
- `RWD_SMTP_FROM`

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
