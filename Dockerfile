FROM rust:1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY crates ./crates
RUN cargo build --release --bin whatsapp-digest

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
RUN groupadd -r -g 10001 appuser \
    && useradd -r -u 10001 -g appuser -d /data -s /sbin/nologin appuser \
    && mkdir -p /data \
    && chown -R appuser:appuser /data
COPY --from=builder /app/target/release/whatsapp-digest /usr/local/bin/whatsapp-digest
USER appuser
VOLUME ["/data"]
EXPOSE 3742
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -f http://127.0.0.1:3742/healthz || exit 1
ENTRYPOINT ["whatsapp-digest", "--server", "--no-browser", "--data-dir", "/data", "--port", "3742"]
