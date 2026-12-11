# syntax=docker/dockerfile:1
# Keeper Hub as a small static image. Build from the repository root: docker build -t ck-hub .

FROM rust:1.100.0-alpine AS build
RUN apk add --no-cache musl-dev
# The image already holds this exact toolchain, so the pin file is not needed (and would only
# try to download extra components).
ENV RUSTUP_TOOLCHAIN=1.100.0
WORKDIR /src
# Prebuild dependencies in a separate layer so BuildKit type=gha caches them across source edits.
COPY Cargo.toml Cargo.lock ./
COPY crates/ck-hub/Cargo.toml crates/ck-hub/Cargo.toml
# The manifest names the loadsim example, so a stub must exist for cargo to read it.
RUN mkdir -p crates/ck-hub/src crates/ck-hub/examples \
 && printf 'fn main() {}\n' > crates/ck-hub/src/main.rs \
 && touch crates/ck-hub/src/lib.rs \
 && printf 'fn main() {}\n' > crates/ck-hub/examples/loadsim.rs \
 && cargo build --release --locked -p ck-hub \
 && rm -rf crates/ck-hub/src crates/ck-hub/examples target/release/ck-hub target/release/deps/ck_hub* target/release/deps/libck_hub* target/release/.fingerprint/ck-hub-*
COPY . .
# Touch the sources: their copied times can be older than the stub build, and cargo would ship the stub.
# The help check fails the build if the binary is still the empty stub.
RUN touch crates/ck-hub/src/main.rs crates/ck-hub/src/lib.rs \
 && cargo build --release --locked -p ck-hub \
 && cp target/release/ck-hub /ck-hub \
 && /ck-hub --help | grep -q -- --listen

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /ck-hub /ck-hub
# The licences of what the Hub is built from, at fixed paths (decision 14). The file is made by
# `cargo about` (see about.toml) and CI checks that it is up to date.
COPY --from=build /src/LICENSE /LICENSE
COPY --from=build /src/THIRD-PARTY-LICENSES /THIRD-PARTY-LICENSES
# Listen on every interface inside the container. Put HTTPS in front of it: the session cookie is
# Secure. Give the database in CK_COSMOS_ENDPOINT and CK_COSMOS_REGION (Cosmos DB); without it the Hub does not start.
ENV CK_LISTEN=0.0.0.0:8088
EXPOSE 8088
USER nonroot
ENTRYPOINT ["/ck-hub"]
