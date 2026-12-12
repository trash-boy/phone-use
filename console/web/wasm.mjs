// Node tests and the browser execute bindings generated from the same Rust crate.
const node = typeof process !== 'undefined' && process.versions?.node;
let runtime;
if (node) {
  const require = process.getBuiltinModule('module').createRequire(import.meta.url);
  runtime = require('../pkg-node/phone_use_console.cjs');
} else {
  runtime = await import('../pkg/phone_use_console.js');
  await runtime.default();
}
export default runtime;
