# All builds and tests run in Docker (see scripts/dev.sh):
#   docker build --target test --build-context examples=../examples -t es-mcp:test .   # fmt + clippy + unit/integration tests
#   docker build -t es-mcp:dev .                  # runtime image
# Builder and runtime must share the Debian release (glibc): trixie ↔ debian13.
#
# Airgap: build `--target deps -t es-mcp:deps` where the internet is reachable,
# carry the image in, then build with
#   --build-arg DEPS_IMAGE=es-mcp:deps --build-arg CARGO_NET_OFFLINE=true
# so no stage needs the network (scripts/dev.sh does this with ES_MCP_OFFLINE=1).
# No `# syntax=` line on purpose: it would pull a frontend image from Docker Hub.
ARG RUST_VERSION=1.100
ARG DEPS_IMAGE=deps
# Runtime base; point it at an internal registry copy in airgapped sites.
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian13:nonroot

FROM rust:${RUST_VERSION}-slim-trixie AS deps
RUN rustup component add rustfmt clippy
WORKDIR /src
# Compile dependencies once (debug + test + release) so source edits only rebuild the crate.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --locked --all-targets \
    && cargo build --locked --release \
    && rm -rf src

FROM ${DEPS_IMAGE} AS source
ARG CARGO_NET_OFFLINE=false
ENV CARGO_NET_OFFLINE=${CARGO_NET_OFFLINE}
COPY src ./src
COPY tests ./tests
RUN touch src/main.rs src/lib.rs

# The examples live outside this directory: --build-context examples=../examples
FROM source AS test
COPY --from=examples . /examples
RUN cargo fmt --check \
    && cargo clippy --locked --all-targets -- -D warnings \
    && cargo test --locked

FROM source AS builder
RUN cargo build --locked --release

FROM ${RUNTIME_IMAGE}
COPY --from=builder /src/target/release/es-mcp /usr/local/bin/es-mcp
# No dataset configuration is built in: mount datasets.yaml into this directory.
ENV ES_MCP_LISTEN=0.0.0.0:8080 \
    ES_MCP_CONFIG_DIR=/etc/es-mcp
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/usr/local/bin/es-mcp"]
