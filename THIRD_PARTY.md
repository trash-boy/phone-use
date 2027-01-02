# 第三方组件

## Project provenance / 项目来源

Phone Use is independently maintained and distributed under the MIT license. It includes code derived from
[Derrors/iphone-control](https://github.com/Derrors/iphone-control) (MIT). The original copyright and permission
notice are preserved in [LICENSE](LICENSE). The historical task design discussion is [issue #50](https://github.com/Derrors/iphone-control/issues/50).

Phone Use 独立维护和发布。继承代码的原始版权及许可声明见 [LICENSE](LICENSE)。
模块级历史对照、审计方法和统计边界见 [Module provenance / 代码来源审计](https://github.com/trash-boy/phone-use/blob/main/docs/provenance.md)。

## Dependencies / 依赖组件

本项目自己的代码以 MIT 发布。下列组件保留各自的许可证。详细分析见 [docs/licensing.md](docs/licensing.md)。

| 组件 | 版本 / 提交 | 许可证 | 引入方式 | 改动 |
|---|---|---|---|---|
| [DeviceKit](https://github.com/devicekit/DeviceKit/blob/fab82bd988405367c915143e293479f481e93ba0/Source/Device.generated.swift) | `fab82bd988405367c915143e293479f481e93ba0` | MIT | `platforms/ios-device/src/models.rs` | 提取 iPhone 和 iPad 的硬件标识与型号名称 |
| [rmcp](https://github.com/modelcontextprotocol/rust-sdk) | 3.11.0 | Apache-2.0（部分历史代码 MIT） | crates.io | 无 |
| [apple-codesign](https://github.com/indygreg/apple-platform-rs) | 0.29.0（取自 Impactor `3rdparty/apple-codesign-0.29.0`） | MPL-2.0 | `vendor/apple-codesign`，`[patch.crates-io]` | Impactor 的 0o755 权限补丁（上游提交 428b42f）；本仓库删掉了上游的 `tests/`、`docs/`、`src/testdata/`（单元测试的证书和密钥样例）、`Cargo.lock`、`Cargo.toml.orig`，Cargo.toml 去掉 `[[test]]` 目标、`zip` 依赖从 2.x 升到 9.5.1（修安全告警；只有公证功能用它写 zip，API 兼容）、`dialoguer` 从 0.11 升到 0.12（和本项目共用 console 0.16；只有它的命令行界面用到，本项目不调用），源码未改（因此 vendor 里的单元测试不能运行，本仓库也不跑它们） |
| [Impactor](https://github.com/claration/impactor) `plume_core` | v2.7.2（提交 b13d99559febd63e3710dfdd0ef8cdd78d10ae13） | MPL-2.0 | `vendor/plume_core` | `src/utils/certificate.rs` 生成证书请求的几行改成 rcgen 0.14 的写法（和本项目共用一份 rcgen，同样只开 `ring`、`pem`）；`src/auth/anisette_data.rs` 的 `get_header` 不再把头的值转成小写（上游把 `X-MMe-Client-Info` 发成小写，苹果回 403，#171；改动处有注释）；`src/utils/certificate.rs` 写开发私钥改成写临时文件（一开始就是 0600）、fsync、改名（本地 `write_key` 保留等价的 0600、fsync、原子写）。保留本地共享签名身份、同账号迁移、团队锁、待用私钥、不自动吊销证书、证书字段兼容，以及 Apple HTTP 连接不复用修复；详见 `vendor/plume_core/provenance.json`；Cargo.toml 把 workspace 继承展开成显式版本、修正 omnisette 路径；reqwest 用 `rustls-no-provider`（不编 aws-lc-rs）；omnisette 改为 `default-features = false, features = ["remote-anisette", "remote-anisette-v3"]` |
| Impactor `plume_store` | 同上 | MIT | `vendor/plume_store` | `src/store.rs` 的 `save`/`save_sync` 改成同步地写临时文件（0600）、fsync、改名、fsync 目录（`write_whole`；原来 `save` 用 `tokio::fs` 原地写，调用方放弃 future 时可能写一半，没加锁的读者也可能读到半截；多实例共用账号目录，见 docs/dev/multi-instance-plan.md 4.2）；Cargo.toml 展开 workspace 继承 |
| Impactor `omnisette` | 同上 | MPL-2.0 | `vendor/omnisette` | `src/lib.rs` 加了 `anisette_url_v3()`/`set_anisette_url_v3()`（原来 v3 地址没有 setter，自建 anisette 服务配不进去）；`src/remote_anisette_v3.rs` 给 `make_reqwest` 加上 15 秒连接 / 30 秒总超时（仅本机回环地址跳过代理，公网仍走系统代理），去掉 `get_headers`/`get_anisette_headers`/`provision`/`bin_deserialize_16`/`base64_decode` 在服务端异常或断连时的 `panic!`/`.unwrap()` 与 WebSocket 断连死循环（改动处均有 `// phone-use:` 注释，文件仍是 MPL-2.0）；新增 `src/state_file.rs`（同样 MPL-2.0）：`state.plist` 在文件锁 `state.lock` 下重读、配置、原子写（0600、fsync、改名），配置时用的地址记在 `AnisetteState.provisioned_by`（和状态同一个文件；旧版本写的没有，读作「来源未知」，旧版本读新文件时忽略这个字段），`get_anisette_headers` 改用它（`provision_shared`），并在发出请求前核对要发的那份状态的来源（`AnisetteConfiguration::set_require_known_origin`、错误 `OriginMismatch`/`OriginUnknown`），供多实例共用账号目录（docs/dev/multi-instance-plan.md 4.2、10.5）；Cargo.toml 展开 workspace 继承，`remote-anisette-v3` 多依赖 `tokio`（`time`，轮询文件锁）；reqwest 用 `rustls-no-provider`；本地 anisette（StoreServicesCore，要苹果 Android 版的 `libstoreservicescore.so` 和没有许可证声明的 git 依赖 `android-loader`）改成可选 feature `local-anisette`，默认 feature 里保留与上游一致，本项目不启用（只用远程 anisette v3） |
| [idevice](https://github.com/jkcoxson/idevice) | 上游 master `89702099`（0.1.68 之后、未发版） | MIT | `vendor/idevice`，`[patch.crates-io]` | 保留该提交的 cryptexd 修复；增加有界的进程启动 NSError 原始归档解析及 domain/code 诊断；增加可选的 typed PID observer、独立 DVT socket 存活观测，以及严格 Boolean 响应解析。RemotePairing 设备复用已认证的无线 RSD 隧道连接设备服务、镜像挂载和 XCTest。来源与改动见 `vendor/idevice/provenance.json`。 |
| [jktcp](https://crates.io/crates/jktcp) | 0.1.8（间接） | MIT | `vendor/jktcp`，`[patch.crates-io]` | 基于本仓库 `5bea928` 的 jktcp 子目录，保留部分写入取消安全、ACK 重传计时和并发握手修复；增加共享驱动的读写独立推进、有界输出队列、错误传播及回归用例。来源与改动见 `vendor/jktcp/provenance.json`。CI 运行这些回归用例（`cargo test --manifest-path vendor/jktcp/Cargo.toml`，跳过需要 root 建 TUN 设备的 `local_tcp`、`handle_speed`） |
| Impactor `plume_utils` | 同上 | MIT | 未 vendor；`platforms/ios-sign/src/bundle.rs` 改写自其 `bundle.rs` | 增加 `BundleType::XCTest`，修复 `.xctest` 漏签 |
| idevice tools | v0.1.68 | MIT | `platforms/ios-device/src/media.rs`、`hid.rs` 的按键/键码表改写自 `tools/src/coredevice_stream.rs`、`hid.rs` | 去掉日志、改错误类型 |
| idevice os_trace_relay | 上游 master `89702099` | MIT | `platforms/ios-device/src/oslog.rs` 的日志条目格式取自 `idevice/src/services/os_trace_relay.rs` | 请求里去掉 Debug 位，解析加越界检查 |
| [WebDriverAgent](https://github.com/appium/WebDriverAgent) | v16.15.3（Appium 官方构建，sha256 2176793538d9…） | BSD-3-Clause | 本机和网关 Docker 镜像在构建时下载并验证，打成未签名 IPA 随镜像分发，许可证在 `/usr/share/licenses/WebDriverAgent/LICENSE`。非容器安装首次签名前按需下载并验证 | 将 Appium 的真机包重新打包为 IPA，不嵌入苹果框架 |
| [usbmuxd](https://github.com/libimobiledevice/usbmuxd) | 系统包（Linux；macOS 自带） | GPL-3.0 | 本机 Docker 镜像带 Debian 的包，作为独立进程运行。对应源码由 Debian 提供，.deb 只声明此依赖 | 无 |

**不随项目分发**：开发者镜像（DDI/Cryptex）、XCTest.framework 等苹果文件；证书、描述文件、配对记录、Apple ID 会话等用户数据。

因为不启用 omnisette 的默认 feature，AGPL-3.0 的过程宏 `remove-async-await` 和没有许可证声明的 `android-loader`/`sysv64` 都不会被编译。

Rust 传递依赖许可证清单由 cargo-about 0.9.3 按 `Cargo.lock` 生成。发布压缩包含 `THIRD_PARTY_LICENSES.html`，.deb 和本机 Docker 镜像将其放在 `/usr/share/doc/phone-use/`。网关镜像的 Rust 和浏览器 WASM 许可证清单见 [浏览器与网关第三方声明](console/THIRD_PARTY.md)。vendor 组件的许可证文件在仓库的 `vendor/<组件>/` 里。

## DeviceKit

Copyright (c) 2015 Dennis Weissmann

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
