# syntax=docker/dockerfile:1.7
# QuarkDriveLite Headless Web (quark-web) — Multi-stage source build (linux/amd64 & linux/arm64)
# License: AGPL-3.0-only

ARG RUST_VERSION=1.98
FROM rust:${RUST_VERSION}-alpine AS builder

RUN apk add --no-cache build-base musl-dev

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
COPY crates ./crates
COPY src/renderer ./src/renderer
COPY tools/agent-mcp.js tools/agent-bridge-client.js ./tools/
COPY src-tauri/Cargo.toml ./src-tauri/Cargo.toml
# Provide a minimal stub for the desktop workspace member so cargo resolves the
# locked workspace cleanly while compiling only `quark-web`.
RUN mkdir -p src-tauri/src && printf 'fn main() {}\n' > src-tauri/src/main.rs

ENV RUSTFLAGS="-C target-feature=+crt-static"
RUN cargo build --release --locked -p quark-web

FROM alpine:3.21 AS runtime

LABEL org.opencontainers.image.title="Quark Drive Lite (Web)" \
      org.opencontainers.image.description="Lightweight native Rust Quark Cloud Drive Web server (AGPL-3.0-only)" \
      org.opencontainers.image.url="https://github.com/xiaodianshiuwu/QuarkDriveLite" \
      org.opencontainers.image.source="https://github.com/xiaodianshiuwu/QuarkDriveLite" \
      org.opencontainers.image.licenses="AGPL-3.0-only"

RUN apk add --no-cache ca-certificates tzdata su-exec wget \
    && mkdir -p /data /downloads \
    && chmod 0700 /data

COPY --from=builder /src/target/release/quark-web /usr/local/bin/quark-web
COPY packaging/docker/entrypoint.sh /usr/local/bin/docker-entrypoint.sh
RUN chmod 0755 /usr/local/bin/quark-web /usr/local/bin/docker-entrypoint.sh

ENV QDL_WEB_BIND=0.0.0.0 \
    QDL_WEB_PORT=8787 \
    QDL_WEB_CONTAINER=1 \
    QK_PROFILE_DIR=/data \
    QDL_WEB_DOWNLOAD_DIR=/downloads \
    PUID=1000 \
    PGID=1000 \
    TZ=Asia/Shanghai

EXPOSE 8787
VOLUME ["/data", "/downloads"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD sh -c 'h="${QDL_WEB_BIND:-127.0.0.1}"; case "$h" in 0.0.0.0|"") h=127.0.0.1 ;; ::) h="[::1]" ;; *:*) h="[$h]" ;; esac; wget -qO- "http://${h}:${QDL_WEB_PORT:-8787}/healthz" >/dev/null' || exit 1

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
