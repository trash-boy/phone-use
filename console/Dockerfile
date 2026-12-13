# syntax=docker/dockerfile:1
# Base images are pinned by multi-arch index digest (tag kept for readability).
# The Rust image matches rust-toolchain.toml; update tag and digest together, e.g.
#   docker buildx imagetools inspect rust:1.99.1-trixie
ARG DEBIAN_IMAGE=debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4
ARG RUST_IMAGE=rust:1.99.1-trixie@sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07
ARG NODE_IMAGE=node:22-trixie-slim@sha256:68c76cfad89921b927eae28ba21407475e29d0ce450afcdbe70c1532db042b64

FROM ${DEBIAN_IMAGE} AS wda
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl unzip zip \
 && rm -rf /var/lib/apt/lists/*
COPY docker/package-wda.sh /package-wda.sh
RUN sh /package-wda.sh /out

# Device stacks run in the browser. OCR runs in a persistent local worker.
FROM ${RUST_IMAGE} AS rust-build
# Parallel rustc jobs. 2 keeps peak memory within a small VPS; CI passes $(nproc).
ARG CARGO_BUILD_JOBS=2
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY core/ ./core/
COPY platforms/ ./platforms/
COPY interfaces/ ./interfaces/
COPY console/wasm/ ./console/wasm/
COPY apps/ ./apps/
COPY vendor/ ./vendor/
# The CLI embeds the settings template (apps/cli/src/envfile.rs).
COPY packaging/env.example ./packaging/env.example
# The source revision (the deploy passes the commit): /api/config reports it and the page compares it with its
# own, so a tab left open across a deploy says to reload. Only the crates reading it rebuild when it changes
ARG ICTL_BUILD_REVISION=dev
ARG PHONE_USE_BUILD_REVISION=${ICTL_BUILD_REVISION}
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -j "${CARGO_BUILD_JOBS}" -p phone-use-gateway -p phone-use-ocr \
    && cp target/release/phone-use-gateway target/release/phone-use-ocr /usr/local/bin/

FROM rust-build AS ocr-assets
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo run --release --locked -j "${CARGO_BUILD_JOBS}" -p phone-use-ocr --example fetch_models -- /models

FROM rust-build AS gateway-notices
COPY docker/about.toml docker/about.hbs docker/web-about.toml /notices/
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    tool="cargo-about-0.9.3-$(uname -m)-unknown-linux-musl" \
    && curl -fsSL --retry 3 "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/${tool}.tar.gz" -o "/tmp/${tool}.tar.gz" \
    && curl -fsSL --retry 3 "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/${tool}.tar.gz.sha256" -o "/tmp/${tool}.tar.gz.sha256" \
    && (cd /tmp && sha256sum -c "${tool}.tar.gz.sha256") \
    && tar -xzf "/tmp/${tool}.tar.gz" -C /tmp \
    && install -m 755 "/tmp/${tool}/cargo-about" /usr/local/bin/cargo-about \
    && cargo about generate --locked -m apps/gateway/Cargo.toml -c /notices/about.toml /notices/about.hbs -o /GATEWAY_LICENSES.html \
    && cargo about generate --locked -m apps/ocr/Cargo.toml -c /notices/about.toml /notices/about.hbs -o /OCR_LICENSES.html \
    && cargo about generate --locked -m console/wasm/Cargo.toml -c /notices/web-about.toml /notices/about.hbs -o /WEB_LICENSES.html

FROM rust-build AS wasm-build
RUN rustup target add wasm32-unknown-unknown
RUN tool="wasm-bindgen-0.2.130-$(uname -m)-unknown-linux-musl" \
    && curl -fsSL --retry 3 "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.130/${tool}.tar.gz" -o "/tmp/${tool}.tar.gz" \
    && curl -fsSL --retry 3 "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.130/${tool}.tar.gz.sha256sum" -o "/tmp/${tool}.tar.gz.sha256sum" \
    && (cd /tmp && awk -v file="${tool}.tar.gz" '{print $1 "  " file}' "${tool}.tar.gz.sha256sum" | sha256sum -c -) \
    && tar -xzf "/tmp/${tool}.tar.gz" -C /tmp \
    && install -m 755 "/tmp/${tool}/wasm-bindgen" /usr/local/bin/wasm-bindgen
COPY console/scripts/build-wasm.sh console/scripts/build-wasm.sh
# The WASM build has its own target cache (separate id and CARGO_TARGET_DIR), so
# it never reuses artifacts written by the native rust-build stage above.
ENV CARGO_TARGET_DIR=/src/target-wasm
ARG ICTL_BUILD_REVISION=dev
ARG PHONE_USE_BUILD_REVISION=${ICTL_BUILD_REVISION}
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=phone-use-wasm-target,target=/src/target-wasm,sharing=locked \
    WASM_BUILD_PROFILE=release sh console/scripts/build-wasm.sh

FROM ${NODE_IMAGE} AS web-build
ARG WEB_BASE=/
WORKDIR /web
COPY console/package.json console/package-lock.json ./
RUN npm ci
COPY console/ ./
COPY --from=wasm-build /src/console/pkg/ ./pkg/
RUN npm run build:assets -- --base="${WEB_BASE}"

FROM ${DEBIAN_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 libstdc++6 libssl3t64 zlib1g \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 control
WORKDIR /app
COPY --from=ocr-assets /models/ /usr/share/phone-use/ocr/
COPY --from=rust-build /usr/local/bin/phone-use-ocr /usr/local/bin/
COPY --from=gateway-notices /OCR_LICENSES.html /usr/share/doc/phone-use/OCR_LICENSES.html
COPY --from=rust-build /usr/local/bin/phone-use-gateway /usr/local/bin/
COPY --from=wda /out/WDA-unsigned.ipa /usr/share/phone-use/WDA-unsigned.ipa
COPY --from=wda /out/licenses/ /usr/share/licenses/
COPY LICENSE THIRD_PARTY.md /usr/share/doc/phone-use/
COPY --from=gateway-notices /GATEWAY_LICENSES.html /usr/share/doc/phone-use/GATEWAY_LICENSES.html
COPY vendor/plume_core/LICENSE /usr/share/licenses/plume_core/LICENSE
COPY vendor/plume_store/LICENSE-MIT-Impactor /usr/share/licenses/plume_store/LICENSE
COPY vendor/omnisette/LICENSE /usr/share/licenses/omnisette/LICENSE
COPY vendor/apple-codesign/LICENSE /usr/share/licenses/apple-codesign/LICENSE
COPY vendor/idevice/LICENSE.txt /usr/share/licenses/idevice/LICENSE.txt
COPY vendor/jktcp/LICENSE /usr/share/licenses/jktcp/LICENSE
COPY --from=web-build /web/dist/ ./dist/
COPY --from=gateway-notices /WEB_LICENSES.html ./dist/licenses/rust-wasm.html
COPY LICENSE ./LICENSE
COPY console/THIRD_PARTY.md ./THIRD_PARTY.md
RUN mkdir -p /app/.runtime && chown -R control:control /app
USER control
ENV OCR_WORKER=/usr/local/bin/phone-use-ocr OCR_MODEL_DIR=/usr/share/phone-use/ocr
RUN --network=none phone-use-ocr --prepare
ENV HOST=0.0.0.0 PORT=8787 RUNTIME_DIR=/app/.runtime WEB_DIST_DIR=/app/dist MALLOC_ARENA_MAX=2
EXPOSE 8787
CMD ["phone-use-gateway"]
