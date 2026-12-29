# OpenLink Universal container image: olud and olu-tui on Debian 12 (slim).
#   docker build -f packaging/docker/Dockerfile -t olu .
# See packaging/docker/README.md for running it.

FROM rust:1.88-slim-bookworm@sha256:38bc5a86d998772d4aec2348656ed21438d20fcdce2795b56ca434cf21430d89 AS build
ARG CARGO_BUILD_JOBS=2
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p olud -p olu-tui \
 && strip target/release/olud target/release/olu-tui

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
# Codec2 for M17 (loaded at run time); the tcd provider is the operator's own build, mounted in
# and named in [codecs] tcd_library (OLU ships none of it).
RUN apt-get update \
 && apt-get install -y --no-install-recommends libcodec2-1.0 ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home-dir /var/lib/olu --shell /usr/sbin/nologin olu \
 && install -d -o olu -g olu -m 0750 /var/lib/olu \
 && install -d -m 0755 /etc/olu
COPY --from=build /src/target/release/olud /src/target/release/olu-tui /usr/bin/
COPY configs/example.toml /usr/share/olu/olu.toml.example
COPY NOTICE LICENSE THIRD_PARTY_LICENSES.md /usr/share/olu/
USER olu
WORKDIR /var/lib/olu
VOLUME ["/var/lib/olu"]
ENV RUST_LOG=info
# The API's health check (the address in [api] listen; 127.0.0.1:8080 by default).
ENV OLU_HEALTH_URL=http://127.0.0.1:8080/api/v1/health
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s \
  CMD olud health --url "$OLU_HEALTH_URL" || exit 1
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/bin/olud"]
CMD ["run", "--config", "/etc/olu/olu.toml"]
