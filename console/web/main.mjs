import wasm from "./wasm.mjs";
import { browserOptions } from "./client.mjs";
import "./styles.css";
import "./viewer-live.mjs";

wasm.mount(browserOptions());
