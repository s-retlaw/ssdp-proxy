# syntax=docker/dockerfile:1
# Build stage: run the unit tests and produce a static musl binary for the
# build platform (x86_64 or aarch64; use `docker buildx --platform` to pick).
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY config config
RUN TARGET="$(rustc -vV | sed -n 's/^host: //p')" \
 && cargo test --locked \
 && cargo build --release --locked --target "$TARGET" \
 && cp "target/$TARGET/release/ssdp-proxy" /ssdp-proxy \
 && /ssdp-proxy --version

# `docker build --target export -o dist .` writes dist/ssdp-proxy to the host.
FROM scratch AS export
COPY --from=build /ssdp-proxy /ssdp-proxy

# Runtime image. Run with host networking and CAP_NET_RAW; see docs/DEPLOY.md.
FROM alpine:3 AS runtime
COPY --from=build /ssdp-proxy /usr/local/bin/ssdp-proxy
ENTRYPOINT ["/usr/local/bin/ssdp-proxy"]
CMD ["--config", "/etc/ssdp-proxy/config.toml"]
