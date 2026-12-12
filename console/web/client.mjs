import wasm from './wasm.mjs';
import * as sdk from './ios/bridge.mjs';
import * as androidSdk from './android/bridge.mjs';
import * as harmonySdk from './harmony/bridge.mjs';
export const browserOptions = () => ({sdk, androidSdk, harmonySdk, staticBase: import.meta.env?.BASE_URL || "/"});
export class BrowserClient extends wasm.BrowserClient {
  constructor(options = {}) {
    super({...browserOptions(), ...options});
    this.snapshot = this.snapshot.bind(this);
    this.subscribe = this.subscribe.bind(this);
  }
}
