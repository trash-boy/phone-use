// Test stand-in for a browser device executor: answers the gateway's frame 14 requests
// (`phone_use_protocol::Request` JSON) the way a phone stack in the page would. FIXTURE_* settings
// shape its behaviour; `event` sends frame 17 device events.
import { fixtureImageBase64 } from './screen-image.mjs';

const WDA_TIMEOUT = 'WDA request timed out (it was sent, the phone may still be carrying it out; take a screenshot first): WDA request timed out';

export function createExecutor({ env = {}, deviceId, event = () => {} }) {
  let taps = 0;
  let typeRequests = 0;
  let recoveryObservationFailures = Number(env.FIXTURE_RECOVERY_OBSERVATION_FAILURES || 0);
  let initialObservationFailures = Number(env.FIXTURE_INITIAL_OBSERVATION_WDA_FAILURES || 0);
  let recoveryTimer;
  let wdaUnavailableUntil = 0;
  const counts = { screenshot: 0, list_elements: 0, launch_app: 0, terminate_app: 0, press_button: 0 };
  const envelopes = [];
  const execute = async (request, envelope = {}) => {
    envelopes.push(envelope);
    if (request.op in counts) counts[request.op]++;
    if (request.op === 'observe') { counts.screenshot++; if (request.limit > 0) counts.list_elements++; }
    if (request.op === 'tap') taps++;
    if (request.op === 'type_text') typeRequests++;
    // Never answered: the gateway's own timeout or cancellation must retire it.
    if (request.op === 'tap' && request.x === 999) return new Promise(() => {});
    const elementDelay = request.op === 'observe' && request.limit === 0 ? 0 : Number(env.FIXTURE_ELEMENTS_DELAY_MS || 0);
    const budget = request.snapshot_timeout_ms ?? 1000;
    const typingError = env.FIXTURE_TYPE_TEXT_ERROR || (!taps && env.FIXTURE_TYPE_TEXT_NEEDS_FOCUS);
    const tapFailure = request.op === 'tap' && taps <= Number(env.FIXTURE_TAP_WDA_FAILURES || 0);
    const initialObservationFailure = request.op === 'observe' && initialObservationFailures > 0;
    if (initialObservationFailure) initialObservationFailures--;
    if (tapFailure) wdaUnavailableUntil = Date.now() + Number(env.FIXTURE_WDA_RECOVERY_MS || 0);
    if (tapFailure && Number(env.FIXTURE_WDA_RECOVERY_MS || 0) > 0) {
      // The page reports WDA restarting, then ready again, with device events.
      event({ type: 'state', state: 'wda_starting' });
      clearTimeout(recoveryTimer);
      recoveryTimer = setTimeout(() => event({ type: 'ready' }), Number(env.FIXTURE_WDA_RECOVERY_MS));
    }
    const recovering = Date.now() < wdaUnavailableUntil;
    const observationFailure = request.op === 'observe' && taps > 0 && (recovering || recoveryObservationFailures > 0);
    if (observationFailure && !recovering) recoveryObservationFailures--;
    const interrupted = tapFailure && env.FIXTURE_TAP_INTERRUPTED;
    const response = tapFailure || observationFailure || initialObservationFailure
      ? { kind: 'error', message: interrupted ? 'WDA disconnected after the request was sent (fixture)' : env.FIXTURE_TAP_ERROR || WDA_TIMEOUT }
      : request.op === 'type_text' && typingError
      ? { kind: 'error', message: typingError }
      : request.op === 'observe'
      ? { kind: 'text', text: JSON.stringify({ deviceId: taps && env.FIXTURE_RECOVERY_FOREIGN_OBSERVATION ? 'different-device' : deviceId, imageBase64: fixtureImageBase64, caption: taps ? 'fixture fresh screen after action' : 'fixture points 390×844', elementsText: env.FIXTURE_STATIC_ELEMENTS ?? (elementDelay > budget ? '' : JSON.stringify({ request, taps, counts })), ...(elementDelay > budget ? { elementsError: 'fixture element budget exceeded' } : {}), timings: { screenshotMs: 0, elementsMs: Math.min(elementDelay, budget), sourceBytes: 64 } }) }
      : request.op === 'screenshot'
      ? { kind: 'image', jpeg_base64: fixtureImageBase64, caption: 'fixture points 390×844', coordinateMapping: { offsetX: request.region?.[0] ?? 0, offsetY: request.region?.[1] ?? 0, scaleX: request.region ? request.region[2] / 390 : 1, scaleY: request.region ? request.region[3] / 844 : 1 } }
      : request.op === 'list_apps' ? { kind: 'text', text: 'Fixture App: com.example.fixture' }
      : { kind: 'text', text: JSON.stringify({ request, taps, counts, typeRequests, envelope: { lang: envelope.lang, timeoutMs: envelope.timeoutMs } }) };
    const delay = request.op === 'observe' ? Math.min(elementDelay, budget) : request.op === 'list_elements' ? elementDelay : 0;
    await new Promise(resolve => setTimeout(resolve, 5 + delay));
    return response;
  };
  return { execute, counts, envelopes, snapshot: () => ({ taps, typeRequests, counts: { ...counts } }), close: () => clearTimeout(recoveryTimer) };
}
