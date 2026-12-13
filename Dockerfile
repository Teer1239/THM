# Container image for the storage monitor.
#
# GitHub builds this for every change (.github/workflows/image.yml) and the
# Pi downloads it with `docker compose pull`. To build on the Pi itself:
#   docker compose up -d --build
# The first start creates the encrypted database and its secret keys in the
# "thm-data" volume. See README.md for the full setup.

# ---- Stage 1: compile the program -------------------------------------------
FROM rust:1-bookworm AS build
WORKDIR /src

# Compile the dependencies first, in their own layer. They change rarely, so a
# rebuild after a code change skips this slow step (SQLCipher + OpenSSL).
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src/bin \
 && echo "fn main() {}" > src/main.rs \
 && echo "fn main() {}" > src/bin/fake-sensor.rs \
 && touch src/lib.rs \
 && cargo build --release --locked \
 && rm -rf src

COPY src ./src
COPY migrations ./migrations
# Compiled into the program: page templates (askama) and the stylesheet
COPY templates ./templates
COPY static ./static
# touch: make sure cargo sees the real sources as newer than the placeholders
RUN touch src/main.rs src/lib.rs && cargo build --release --locked --bin storage-monitor

# ---- Stage 2: the small image that actually runs ------------------------------
FROM debian:bookworm-slim

# ca-certificates: needed later to talk to Telegram over HTTPS.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin thm \
 && mkdir -p /data \
 && chown thm:thm /data \
 && chmod 700 /data

COPY --from=build /src/target/release/storage-monitor /usr/local/bin/storage-monitor

# Run as an unprivileged user, never as root.
USER thm
ENV THM_DATA_DIR=/data \
    THM_LISTEN=0.0.0.0:8080
VOLUME ["/data"]
EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD ["storage-monitor", "healthcheck"]

ENTRYPOINT ["storage-monitor"]
CMD ["serve"]
