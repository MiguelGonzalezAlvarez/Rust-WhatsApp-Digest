FROM rust:1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY crates ./crates
RUN cargo build --release --bin whatsapp-digest

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/whatsapp-digest /usr/local/bin/whatsapp-digest
VOLUME ["/data"]
EXPOSE 3742
ENTRYPOINT ["whatsapp-digest", "--server", "--no-browser", "--data-dir", "/data", "--port", "3742"]
