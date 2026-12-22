FROM rust:1.99.1-bookworm@sha256:4715c3ad743951a3cea90e8b432f2a17e0ef5f3f3c3abf75108879e783b396f0 AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY configs ./configs
COPY docs/decisions/release-qualification-v1.json ./docs/decisions/release-qualification-v1.json
COPY docs/decisions/paired-arena-v1.json ./docs/decisions/paired-arena-v1.json
ARG RINNEGAN_BUILD_REVISION
RUN RINNEGAN_BUILD_REVISION="${RINNEGAN_BUILD_REVISION}" cargo build --release --locked -p rinnegan-cli -p rinnegan-arena

FROM debian:bookworm-slim@sha256:311f7a192fd9a92b165a86b32fa3aae9005b11849bfb1db2d4fd784559ee464f
COPY --from=builder /src/target/release/rinnegan /usr/local/bin/rinnegan
COPY --from=builder /src/target/release/rinnegan-arena /usr/local/bin/rinnegan-arena
COPY --from=builder /src/configs /app/configs
RUN mkdir -p /work /output && chmod 0555 /work && chown 65532:65532 /output
WORKDIR /work
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/rinnegan"]
