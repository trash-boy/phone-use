# Browser/cloud third-party components

The gateway image builds `phone-use-gateway` and the browser assets from this repository. It redistributes the unsigned WDA IPA, repackaged from the checksum-verified Appium release, and includes Appium's BSD-3-Clause license at `/usr/share/licenses/WebDriverAgent/LICENSE`.

The Rust `phone-use-ocr` worker uses RTen with PaddlePaddle's [PP-OCRv5 mobile detection](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx) and [recognition](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_rec_onnx) models and the [PaddleOCR dictionary](https://github.com/PaddlePaddle/PaddleOCR/blob/5cf92330404ea5860077b488557bdce2268e980e/ppocr/utils/dict/ppocrv5_dict.txt). The image includes the unmodified files and their Apache-2.0 license in `/usr/share/phone-use/ocr/` and the worker's dependency notices in `/usr/share/doc/phone-use/OCR_LICENSES.html`. The worker adapts legacy ONNX operator attributes in memory when loading the recognition graph. The pinned revisions are in `apps/ocr/examples/fetch_models.rs`.

The repository [MIT license](../LICENSE), [third-party notices](../THIRD_PARTY.md), and `GATEWAY_LICENSES.html` generated from the locked Rust dependencies ship in `/usr/share/doc/phone-use/`. Vendored components retain their licenses under `/usr/share/licenses/`. The MPL-2.0 covered source is available in `vendor/` in the [Phone Use repository](https://github.com/trash-boy/phone-use), as described in the [licensing guide](../docs/licensing.md). The browser build serves its generated `WEB_LICENSES.html` at `licenses/rust-wasm.html`, along with the scrcpy and Tango notices in `licenses/`.

| Component | Pinned version/source | License/reuse |
|---|---|---|
| [@limrun/device-install](https://www.npmjs.com/package/@limrun/device-install/v/0.1.0) | 0.1.0; published package metadata | MIT as declared by the package. The first browser implementation used its USB chooser, pairing, relay close and IndexedDB store APIs, with a checksum-verified ESM patch for stream cleanup, framing, flow control, independent receive/ACK progress and bounded USB writes. |
| [iphone-control PR #34](https://github.com/Derrors/iphone-control/pull/34) | commit [ff78e757](https://github.com/Derrors/iphone-control/commit/ff78e757) | MIT; `web/interaction.mjs` adapts object-fit screenshot coordinate conversion and pointer tap/swipe/long-press behavior. Copyright (c) 2026 iphone-control contributors. |
| Leptos | 0.8.23 | MIT; Rust/WASM client-rendered UI. Rust dependency metadata is pinned in the root Cargo.lock. |
| wasm-bindgen / web-sys | 0.2.130 / 0.3.107 | MIT OR Apache-2.0; generated browser bindings and DOM/browser API access. |
| ws | 8.22.2 | MIT; test-only dependency, with its license retained in node_modules. |
| plist | 5.1.0 | MIT; test-only dependency, with its own and transitive notices retained in node_modules. |
| Vite / Playwright | package-lock.json | Build/test dependencies retain their package licenses; the browser runtime image contains compiled assets. |

The published device-install package declares MIT and omits a LICENSE file in its npm tarball. The current [typescript-sdk repository root license](https://github.com/limrun-inc/typescript-sdk/blob/main/LICENSE) is Apache-2.0 (Copyright 2026 Limrun). This report distinguishes published artifact metadata from the repository's license; it does not describe the entire upstream repository as MIT. Upstream licensing clarification should accompany redistribution beyond this source implementation.

MIT permission text (published package metadata and adapted MIT interaction code):

> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.
