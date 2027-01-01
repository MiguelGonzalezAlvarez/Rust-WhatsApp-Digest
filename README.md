# Rust-WhatsApp-Digest 🦀📩

Aplicación ligera en **Rust** que funciona en segundo plano para vigilar tus grupos de WhatsApp, filtrar ruido localmente (**0 tokens** en días tranquilos), detectar encuestas nativas automáticamente y avisarte por **email gratis con Resend (3.000/mes por defecto)** o notificaciones push con `ntfy.sh` **solo cuando haya una cena, quedada o algo importante que encaje con tu criterio**.

Diseñada como un proyecto open-source operado bajo el enfoque de **AI Software Factory** (ciclo de 6 etapas, contexto compartido, revisión independiente e infraestructura de aprendizaje continuo).

---

## ✨ Características Principales

- **Email gratis con Resend por defecto (3.000 emails/mes sin tarjeta):** Al abrir la app, un asistente guiado de **Paso 1** te muestra cómo crear tu cuenta gratuita en [`resend.com`](https://resend.com), generar tu API Key (`re_...`) y conectarla en 1 clic con `smtp.resend.com` y `onboarding@resend.dev` ya preconfigurados.
- **Alternativas integradas en 1 clic:** Si prefieres no registrar cuenta, puedes cambiar a notificaciones push gratis con [`ntfy.sh`](https://ntfy.sh/) (topic privado `rwd-...` autogenerado), combinar **Ambos** (email + push), o usar presets de **Brevo** (300/día gratis), **Gmail** (App Password) o cualquier servidor SMTP personalizado.
- **Flujo en 4 pasos:** Conecta tu API Key gratuita de Resend (o cambia a `ntfy.sh`) → añade un grupo y qué quieres detectar → escanea el QR de WhatsApp → simula una encuesta real o deja el repaso diario automático.
- **Consumo mínimo de tokens (Zero-Token Pre-Filter):**
  - Los días sin actividad o solo con ruido (*"jaja"*, *"ok"*, stickers, emojis) terminan en local con **0 tokens**.
  - Las **encuestas nativas de WhatsApp** se detectan directamente por protocolo sin gastar IA.
  - Solo si hay conversación real se envía una transcripción compactada a un modelo ligero (**Gemini Flash**, **Ollama local** o cualquier endpoint compatible con OpenAI).
- **100% Rust nativo:** Basado en `whatsapp-rust` (protocolo Multi-Device cifrado de extremo a extremo) + SQLite integrado + envío SMTP con `lettre`. Sin Electron ni navegador oculto.
- **Bandeja del sistema y autoarranque:** Integración nativa con la bandeja del sistema (Linux D-Bus, Windows y macOS) con indicador de estado en vivo y menú rápido, además de soporte para autoarranque al iniciar sesión en el escritorio (`auto-launch`).
- **Privacidad local:** Solo guarda mensajes de los grupos que tú hayas configurado explícitamente.
- **Listo para crecer:** Núcleo desacoplado (`crates/core`) preparado para futuras versiones móviles (UniFFI / Tauri Mobile) y despliegue 24/7 en servidor con `Docker` (`--server --no-browser`).

---

## 🏗️ Arquitectura del Workspace

```text
Rust-WhatsApp-Digest/
├── crates/
│   ├── core/          # Lógica pura en Rust (SQLite, filtro 0-tokens, IA, SMTP, whatsapp-rust, scheduler)
│   └── app/           # Binario de escritorio/servidor + UI web local con QR en vivo
├── contrib/           # Unidad de servicio systemd para Linux (whatsapp-digest.service)
├── .factory/          # AI Software Factory (manual, POLICY.md, ADRs, learnings, prompts, preflight & gates)
├── .github/           # CI en Rust + templates de Intake y Review
├── .env.example       # Plantilla segura de variables RWD_SMTP_* (copiar a .env, nunca commitear)
├── AGENTS.md          # Contexto compartido y reglas para agentes autónomos
├── CONTRIBUTING.md    # Guía para abrir issues, ejecutar checks locales y revisar PRs de la Factory
├── Dockerfile         # Contenedor listo para despliegue 24/7 en VPS/Cloud
└── docker-compose.yml
```

---

## 🚀 Inicio Rápido (PC en segundo plano)

### Opción A — Binario precompilado (Recomendado)
Descarga el ejecutable para tu sistema operativo desde [GitHub Releases](https://github.com/MiguelGonzalezAlvarez/Rust-WhatsApp-Digest/releases):
- **Linux (x86_64):** `whatsapp-digest-v*-x86_64-unknown-linux-gnu.tar.gz`
- **macOS Apple Silicon (M1/M2/M3):** `whatsapp-digest-v*-aarch64-apple-darwin.tar.gz`
- **macOS Intel (x86_64):** `whatsapp-digest-v*-x86_64-apple-darwin.tar.gz`
- **Windows (x86_64):** `whatsapp-digest-v*-x86_64-pc-windows-msvc.zip`

Descomprime el archivo y abre `whatsapp-digest` (`whatsapp-digest.exe` en Windows).

### Opción B — Compilar desde código fuente
Si dispones de la cadena de herramientas de [Rust (stable)](https://rustup.rs/):
```bash
cargo run --release --bin whatsapp-digest
```
Se abrirá automáticamente el panel en `http://127.0.0.1:3742`:
1. **Paso 1 — Conecta tu API Key gratuita de Resend:** entra en [`https://resend.com`](https://resend.com), crea una cuenta gratuita (3.000 emails/mes sin tarjeta, con el mismo correo donde quieras recibir los avisos), genera una clave en **API Keys → Create API Key** (*Sending access*, empieza por `re_...`), pégala y pulsa **Guardar API Key y continuar**. (Si prefieres no registrarte, pulsa el botón secundario para usar **ntfy.sh** gratis).
2. **Paso 2 — Añade tus grupos:** usa los accesos rápidos o escribe el nombre exacto del grupo, tu correo destino y qué quieres que detecte.
3. **Paso 3 — Vincula WhatsApp:** escanea el QR desde **WhatsApp → Dispositivos vinculados**.
4. **Paso 4 — Ajustes avanzados y pruebas:** verifica el flujo en un clic con **Probar envío de email**, **Simular encuesta** (0 tokens) o **Ejecutar repaso de últimas 24h**.

### ⚡ Configurar Resend en 1 minuto (por defecto)
1. Crea tu cuenta gratuita en [`https://resend.com`](https://resend.com) usando el mismo correo electrónico en el que quieres recibir los avisos.
2. Abre **API Keys → Create API Key** (permiso *Sending access*) y copia tu clave `re_...`.
3. Pégala en la tarjeta de **Paso 1** al abrir `http://127.0.0.1:3742` y pulsa **Guardar API Key y continuar**. La app preconfigura automáticamente `smtp.resend.com:587`, usuario `resend` y remitente `onboarding@resend.dev`.
4. Añade un grupo en el **Paso 2** y pulsa **Simular encuesta y enviar alerta real** en el **Paso 4** para recibir tu primer email de prueba a **0 tokens**.

### 🔔 ¿Prefieres push gratis sin registro (`ntfy.sh`) u otro proveedor SMTP?
En el **Paso 1** (o en **Paso 4 → Ajustes avanzados**) puedes cambiar de canal en cualquier momento:
- **Push gratis (`ntfy.sh`, sin registro):** cada instalación genera automáticamente un topic privado (`rwd-...`). Abre el enlace `https://ntfy.sh/<tu-topic>` en tu móvil o navegador y el correo destino pasará a ser opcional.
- **Brevo (300 emails/día gratis):** `smtp-relay.brevo.com`, puerto `587`.
- **Gmail (Contraseña de aplicación):** `smtp.gmail.com`, puerto `587` (crea una clave de 16 letras en `myaccount.google.com/apppasswords`).
- **SMTP personalizado o Ambos (Email + Push ntfy):** configurable desde el desplegable de canal.

### Modo demonio silencioso y opciones de ejecución
```bash
cargo run --release --bin whatsapp-digest -- --no-browser --no-tray
```
- `--no-browser`: no abrir automáticamente el navegador al arrancar.
- `--no-tray`: desactivar el icono en la bandeja del sistema (recomendado para entornos headless o servidores sin GUI).
- `--data-dir <DIR>`: ruta personalizada para almacenar las bases de datos SQLite (`digest.db`, `whatsapp_session.db`). Por defecto utiliza la ruta estándar de la plataforma (`~/.config/rust-whatsapp-digest` en Linux).
- `--port <PORT>`: puerto HTTP local para el panel y emparejamiento (por defecto `3742`).

### Servicio systemd en Linux (arranque en segundo plano desatendido)
Para ejecutar `whatsapp-digest` como servicio de usuario permanente con inicio automático:
```bash
mkdir -p ~/.config/systemd/user
cp contrib/whatsapp-digest.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now whatsapp-digest.service
```
El archivo de servicio [`contrib/whatsapp-digest.service`](./contrib/whatsapp-digest.service) ejecuta el binario con `--no-browser --no-tray`, aislamiento seguro (`NoNewPrivileges=yes`, `PrivateTmp=yes`) y carga opcional de variables de entorno desde `~/.config/rust-whatsapp-digest/env` o `.env`.


### Modo servidor 24/7 con Docker y seguridad por token
```bash
docker compose up -d
```
Por defecto, `docker-compose.yml` enlaza el puerto exclusivamente a `127.0.0.1:3742:3742` para evitar la exposición directa a internet no autorizado.

Para despliegues 24/7 en VPS / Docker, copia [`.env.example`](./.env.example) a `.env` (nunca se commitea):
1. **Autenticación obligatoria en modo `--server`:** Configura `RWD_ACCESS_TOKEN` con una clave robusta (o pasa `--auth-token`). La app protege todas las rutas del panel y de la API mediante cabecera `Authorization: Bearer <token>` o cookie de sesión `HttpOnly` (solo el healthcheck `/healthz` está exento). Si ejecutas `--server` sin token, la app fallará al arrancar salvo que indiques explícitamente `--allow-unauthenticated` (por ejemplo, tras un reverse proxy con auth propia).
2. **Protección anti-CSRF en peticiones mutantes:** Cualquier petición `POST`, `PUT` o `DELETE` cuya cabecera `Origin` (si está presente) no coincida con el `Host` / `X-Forwarded-Host` se rechaza automáticamente con `403 Forbidden`.
3. **Respaldo SMTP por variables de entorno:**
   - `RWD_SMTP_HOST` (ej. `smtp.resend.com` o `smtp-relay.brevo.com`)
   - `RWD_SMTP_PORT` (ej. `587`)
   - `RWD_SMTP_USERNAME`
   - `RWD_SMTP_PASSWORD`
   - `RWD_SMTP_FROM`

---

## 💾 Respaldo y Restauración de Datos (Backup & Restore)

Toda la configuración de usuario, reglas activas y claves de sesión de WhatsApp se almacenan localmente en SQLite dentro del directorio de datos de la aplicación (`data_dir`):
- **Linux:** `~/.config/rust-whatsapp-digest/`
- **Windows:** `%APPDATA%\rust-whatsapp-digest\` (ej. `C:\Users\<Usuario>\AppData\Roaming\rust-whatsapp-digest\`)
- **macOS:** `~/Library/Application Support/rust-whatsapp-digest/`
- *(O la ruta indicada mediante el argumento `--data-dir <DIR>`)*

### Archivos de la base de datos
1. **`digest.db`:** Almacena la configuración general (`app_settings`), las reglas de grupos (`watch_rules`), el historial de resúmenes diarios (`digest_logs`) y los grupos conocidos (`known_groups`).
2. **`whatsapp_session.db`:** Almacena las credenciales criptográficas de la sesión Multi-Device vinculada con WhatsApp. **Conservar este archivo evita tener que volver a escanear el código QR al migrar o reiniciar el servicio.**

### Procedimiento seguro de respaldo (Backup)
1. **Detener el demonio o servicio:** Para garantizar que todas las transacciones en modo SQLite WAL (`-wal` / `-shm`) se vuelquen íntegramente a disco sin riesgo de corrupción:
   ```bash
   # Si usas el servicio systemd en Linux:
   systemctl --user stop whatsapp-digest.service

   # Si usas Docker:
   docker compose down

   # Si se ejecuta en escritorio, cierra la app desde el icono de la bandeja o detén el proceso en terminal (Ctrl+C).
   ```
2. **Copiar o empaquetar el directorio de datos:**
   ```bash
   # Ejemplo en Linux / macOS:
   tar -czf whatsapp-digest-backup-$(date +%Y%m%d).tar.gz -C ~/.config/rust-whatsapp-digest .
   ```

### Procedimiento de restauración (Restore)
1. Asegúrate de que no haya ninguna instancia de `whatsapp-digest` en ejecución.
2. Extrae o copia los archivos de respaldo (`digest.db`, `whatsapp_session.db`) en el directorio de datos de la nueva máquina o entorno.
3. En entornos Unix/Linux, preserva los permisos de seguridad restringidos recomendados por la aplicación:
   ```bash
   chmod 700 ~/.config/rust-whatsapp-digest
   chmod 600 ~/.config/rust-whatsapp-digest/*.db
   ```
4. Inicia la aplicación o servicio. Tu sesión de WhatsApp, reglas y ajustes se reanudarán inmediatamente sin necesidad de volver a vincular el teléfono.

---

## 🏭 AI Software Factory

Este repositorio implementa el modelo de **AI Software Factory** (automatización por etapas + infraestructura de aprendizaje):

1. **Intake (`stage:intake`)**: Toda mejora o bug entra como GitHub Issue estructurado con criterios de aceptación.
2. **Triage (`stage:triage`)**: Clasificación, impacto/esfuerzo y detección de contexto faltante (`.factory/prompts/triage.md`).
3. **Planning (`stage:planning`)**: Plan concreto de archivos, impacto en tokens y pruebas (`.factory/prompts/planner.md`).
4. **Building (`stage:building`)**: Implementación en rama (`factory/issue-<N>-<slug>`) y paso obligatorio por `.factory/scripts/factory-check.sh` (escaneo de secretos/higiene, `cargo fmt`, `clippy -D warnings`, `cargo test`).
5. **Review (`stage:review`)**: Revisión por un agente **independiente** al autor (`.factory/prompts/reviewer.md`).
6. **Done (`stage:done`)**: Merge (automático solo bajo [`.factory/POLICY.md`](./.factory/POLICY.md) o humano si toca CI/políticas) y registro de aprendizajes en `.factory/LEARNINGS.md`.

Para ejecución desatendida y programada:
- **Preflight de seguridad:** `.factory/scripts/factory-preflight.sh` valida herramientas, autenticación `gh`, árbol limpio, ausencia de `.env` rastreado, PRs abiertos y siguiente issue elegible.
- **Política y Circuit Breaker:** [`.factory/POLICY.md`](./.factory/POLICY.md) (máximo 1 issue por ejecución, sin push directo a `main`, bloqueo `stage:blocked` tras 2 intentos fallidos).
- **Runbook programado:** [`.factory/prompts/autonomous-loop.md`](./.factory/prompts/autonomous-loop.md) listo para pegar en `/schedule` o `/automation`.
- **Contribución humana:** consulta [`CONTRIBUTING.md`](./CONTRIBUTING.md) para abrir issues, ejecutar los gates localmente y revisar PRs de la Factory.

---

## ⚠️ Aviso

Este proyecto utiliza `whatsapp-rust`, una implementación comunitaria no oficial del protocolo WhatsApp Web. No está afiliado con WhatsApp ni Meta. Úsalo de forma responsable en modo lectura pasiva.
