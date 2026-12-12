# syntax=docker/dockerfile:1
# phone-use 镜像：一个 Rust 二进制 + Debian 的 usbmuxd。
# 所有版本锁在 ARG 里；Rust 依赖由 Cargo.lock 锁定（--locked）。

ARG DEBIAN_IMAGE=debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4
# Matches rust-toolchain.toml (which .dockerignore keeps out of the build context,
# so the image's toolchain is used as is).
ARG RUST_IMAGE=rust:1.99.1-trixie@sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07

ARG NODE_IMAGE=node:22-trixie-slim@sha256:68c76cfad89921b927eae28ba21407475e29d0ce450afcdbe70c1532db042b64

FROM ${RUST_IMAGE} AS wasm-build
WORKDIR /src
COPY . .
RUN rustup target add wasm32-unknown-unknown
RUN tool="wasm-bindgen-0.2.130-$(uname -m)-unknown-linux-musl" \
    && curl -fsSL --retry 3 "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.130/${tool}.tar.gz" -o "/tmp/${tool}.tar.gz" \
    && curl -fsSL --retry 3 "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.130/${tool}.tar.gz.sha256sum" -o "/tmp/${tool}.tar.gz.sha256sum" \
    && (cd /tmp && awk -v file="${tool}.tar.gz" '{print $1 "  " file}' "${tool}.tar.gz.sha256sum" | sha256sum -c -) \
    && tar -xzf "/tmp/${tool}.tar.gz" -C /tmp \
    && install -m 755 "/tmp/${tool}/wasm-bindgen" /usr/local/bin/wasm-bindgen
COPY browser-control/scripts/build-wasm.sh browser-control/scripts/build-wasm.sh
# The WASM build has its own target cache (separate id and CARGO_TARGET_DIR), so
# it never reuses artifacts written by the native rust-build stage above.
ENV CARGO_TARGET_DIR=/src/target-wasm
ARG ICTL_BUILD_REVISION=dev
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=phone-use-wasm-target,target=/src/target-wasm,sharing=locked \
    WASM_BUILD_PROFILE=release sh browser-control/scripts/build-wasm.sh

FROM ${NODE_IMAGE} AS web-build
WORKDIR /web
COPY browser-control/package.json browser-control/package-lock.json ./
RUN npm ci
COPY browser-control/ ./
COPY --from=wasm-build /src/browser-control/pkg/ ./pkg/
RUN npm run build:assets -- --base=./

# ---- 编译 ----
# 依赖下载和编译产物放在构建缓存里：改 README、compose 等不再从头编译约 570 个 crate
# registry、git 缓存用 sharing=locked：build 和 notices 两个阶段会并行，缓存是空的时候（CI 上每次都是）
# 两边同时检出 git 依赖（idevice）会互相踩坏文件
FROM ${RUST_IMAGE} AS build
WORKDIR /src
COPY . .
COPY --from=web-build /web/dist/ /console-dist/
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/src/target \
    PHONE_USE_CONSOLE_EMBED=/console-dist cargo build --release --locked -p phone-use \
 && cp target/release/phone-use /phone-use

# ---- 第三方许可证清单（cargo-about，按 Cargo.lock 生成，含 MIT/Apache 等要求随附的许可证全文）----
FROM ${RUST_IMAGE} AS notices
ARG CARGO_ABOUT_VERSION=0.9.3
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    cargo install --locked --features cli "cargo-about@${CARGO_ABOUT_VERSION}"
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    cargo about generate --locked -m apps/phone-use/Cargo.toml -c docker/about.toml docker/about.hbs \
      -o /THIRD_PARTY_LICENSES.html

# ---- WebDriverAgent：Appium 官方构建的未签名真机包，重新打成 IPA ----
# 计划改为本项目在 macOS CI 上自己编译（docs/dev/archive/roadmap.md 阶段 7）
FROM ${DEBIAN_IMAGE} AS wda
ARG WDA_VERSION=v16.15.3
ARG WDA_SHA256=2176793538d902f6b1e61291e9997f68d306541f222ea715d256a7c6ce9d4fc5
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl unzip zip \
 && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL -o /tmp/wda.zip \
      "https://github.com/appium/WebDriverAgent/releases/download/${WDA_VERSION}/WebDriverAgentRunner-Runner.zip" \
 && echo "${WDA_SHA256}  /tmp/wda.zip" | sha256sum -c - \
 && mkdir -p /w/Payload /out/licenses/WebDriverAgent && cd /w/Payload && unzip -q /tmp/wda.zip \
 && cd /w && zip -qry /out/WDA-unsigned.ipa Payload \
 && curl -fsSL -o /out/licenses/WebDriverAgent/LICENSE \
      "https://raw.githubusercontent.com/appium/WebDriverAgent/${WDA_VERSION}/LICENSE"

# ---- 运行镜像 ----
FROM ${DEBIAN_IMAGE}
# usbmuxd 用 Debian 的包（GPL-3.0，独立进程运行；源码可从 Debian 获取）
RUN apt-get update \
 && apt-get install -y --no-install-recommends usbmuxd ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /phone-use /usr/local/bin/phone-use
COPY --from=wda /out/WDA-unsigned.ipa /usr/share/phone-use/WDA-unsigned.ipa
COPY --from=wda /out/licenses/ /usr/share/licenses/
COPY LICENSE THIRD_PARTY.md /usr/share/doc/phone-use/
COPY --from=notices /THIRD_PARTY_LICENSES.html /usr/share/doc/phone-use/THIRD_PARTY_LICENSES.html
COPY vendor/plume_core/LICENSE /usr/share/licenses/plume_core/LICENSE
COPY vendor/plume_store/LICENSE-MIT-Impactor /usr/share/licenses/plume_store/LICENSE
COPY vendor/omnisette/LICENSE /usr/share/licenses/omnisette/LICENSE
COPY vendor/apple-codesign/LICENSE /usr/share/licenses/apple-codesign/LICENSE
# usbmuxd 把配对记录写在 /var/lib/lockdown，指到数据目录里，删掉重建容器也不丢
RUN rm -rf /var/lib/lockdown && ln -s /var/lib/phone-use/lockdown /var/lib/lockdown
ENV ICTL_MANAGE_USBMUXD=1
ENV ICTL_DATA_DIR=/var/lib/phone-use
# 截图处理时临时分配几十 MB；glibc 默认按线程开很多 arena，释放后也不还给系统，看起来像内存涨了不回落
ENV MALLOC_ARENA_MAX=2
LABEL org.opencontainers.image.title="phone-use" \
      org.opencontainers.image.description="Drive a real iPhone from Linux: WebDriverAgent + CoreDevice HID + MCP, single Rust binary" \
      org.opencontainers.image.licenses="MIT AND MPL-2.0" \
      org.opencontainers.image.source="https://github.com/Derrors/iphone-control"
ENTRYPOINT ["phone-use"]
CMD ["daemon"]
