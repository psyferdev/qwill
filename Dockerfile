# A public Qwill node: the chain, its HTTP API and the web app, in one container.
#
# Hosts that set $PORT (Railway, Render, Fly) get the node on that port, on
# 0.0.0.0, behind their HTTPS proxy. The chain is kept in /data: mount a volume
# there, or every redeploy starts a new chain.
#
# Settings (environment variables):
#   PUBLIC_URL     how the world reaches the node, e.g. https://qwill.up.railway.app
#                  (on Railway it defaults to https://$RAILWAY_PUBLIC_DOMAIN)
#   ALLOW_ORIGIN   a website allowed to use the node from browsers (Qwillscan's URL)
#   PORT           the port to listen on (default 7878)

FROM rust:1.97-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY guests guests
RUN cargo build --release --locked -p qwill-cli --bin qwill

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/qwill /usr/local/bin/qwill
COPY deploy/start.sh /usr/local/bin/qwill-start
RUN chmod +x /usr/local/bin/qwill-start && mkdir -p /data
EXPOSE 7878
CMD ["qwill-start"]
