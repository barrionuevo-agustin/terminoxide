FROM rust:1.100.1-bookworm AS build
WORKDIR /workspace
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY proto/ proto/
RUN cargo build --locked --release -p terminoxide-cli

FROM build AS test
RUN cargo test --locked --workspace

FROM debian:bookworm-slim AS runtime
LABEL org.opencontainers.image.source="https://github.com/barrionuevo-agustin/terminoxide" \
      org.opencontainers.image.title="Terminoxide" \
      org.opencontainers.image.licenses="Apache-2.0"
COPY --from=build /workspace/target/release/terminoxide /usr/local/bin/terminoxide
COPY LICENSE NOTICE /usr/share/doc/terminoxide/
ENTRYPOINT ["/usr/local/bin/terminoxide"]
