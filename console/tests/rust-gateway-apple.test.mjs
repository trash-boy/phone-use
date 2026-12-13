import assert from 'node:assert/strict';
import { contract, token, harness, peer } from './helpers/rust-gateway.mjs';

// Apple ID on the gateway (/api/apple*) and the `wdaSign` service call with the fake signer
// (PHONE_USE_FIXTURE_WDA_SIGN=1: any password asks for a code, 123456 signs in, packages are dummies).

const fake = { PHONE_USE_FIXTURE_WDA_SIGN: '1' };

contract('Apple ID sign-in takes the access token, a password and a 6-digit code, and never echoes the password', async t => {
  const app = await harness(t, fake);
  assert.equal((await app.api('/api/apple', 'wrong-token')).status, 401);
  assert.equal((await app.api('/api/apple/login', 'wrong-token', { email: 'a@example.com', password: 'secret-pw' })).status, 401);
  assert.deepEqual(await (await app.api('/api/apple')).json(), { signedIn: false });
  assert.equal((await app.api('/api/apple/code', token, { code: '123456' })).status, 409);
  assert.equal((await app.api('/api/apple/login', token, { email: 'nope', password: 'x' })).status, 400);
  const login = await app.api('/api/apple/login', token, { email: 'a@example.com', password: 'secret-pw' });
  assert.equal(login.status, 200);
  assert.deepEqual(await login.json(), { state: 'needs_code' });
  assert.deepEqual(await (await app.api('/api/apple')).json(), { signedIn: false, pending: 'code' });
  assert.equal((await app.api('/api/apple/code', token, { code: '12ab' })).status, 400);
  const code = await app.api('/api/apple/code', token, { code: '123456' });
  assert.deepEqual(await code.json(), { state: 'signed_in' });
  const status = await (await app.api('/api/apple')).json();
  assert.equal(status.signedIn, true); assert.equal(status.email, 'a@example.com'); assert.ok(status.team);
  assert.ok(!app.logs().includes('secret-pw') && !app.output().includes('secret-pw'));
  assert.deepEqual(await (await app.api('/api/apple/logout', token, {})).json(), { signedIn: false });
  assert.deepEqual(await (await app.api('/api/apple')).json(), { signedIn: false });
});

contract('wdaSign asks for an Apple ID first, then signs once per device; the package downloads with the session token only', async t => {
  const app = await harness(t, fake);
  const session = await app.session();
  const browser = await peer(t, session);
  const first = await browser.service({ service: 'wdaSign' });
  assert.equal(first.ok, false);
  assert.match(first.error, /^apple_signin_required:/);
  assert.equal((await app.api(`/api/sessions/${session.id}/wda.ipa`, session.token)).status, 404);

  await app.api('/api/apple/login', token, { email: 'a@example.com', password: 'pw' });
  await app.api('/api/apple/code', token, { code: '123456' });
  const signed = await browser.service({ service: 'wdaSign' });
  assert.equal(signed.ok, true, JSON.stringify(signed));
  const { bundleId, expiresAt, size, sha256, url } = signed.result;
  assert.match(bundleId, /^com\.facebook\.WebDriverAgentRunner\.xctrunner\./);
  assert.ok(Date.parse(expiresAt) > Date.now() + 6 * 86400e3);
  assert.equal(url, `/api/sessions/${session.id}/wda.ipa`);

  assert.equal((await app.api(url, 'wrong-token')).status, 401);
  assert.equal((await app.api(url, token)).status, 401, 'the access token is not the session token');
  const download = await app.api(url, session.token);
  assert.equal(download.status, 200);
  assert.equal(download.headers.get('content-type'), 'application/octet-stream');
  assert.equal(Number(download.headers.get('content-length')), size);
  const bytes = Buffer.from(await download.arrayBuffer());
  assert.equal(bytes.length, size);
  const { createHash } = await import('node:crypto');
  assert.equal(createHash('sha256').update(bytes).digest('hex'), sha256);

  const cached = await browser.service({ service: 'wdaSign' });
  assert.equal(cached.result.sha256, sha256);
  const forced = await browser.service({ service: 'wdaSign', force: true });
  assert.notEqual(forced.result.sha256, sha256);
  assert.equal((await browser.service({ service: 'wdaSign', force: 'yes' })).error, 'Invalid wdaSign call');
  assert.match(app.logs(), /service=wdaSign ok=true/);
});

contract('wdaSign is refused for non-iOS sessions, which have no WDA package route', async t => {
  const app = await harness(t, fake);
  await app.api('/api/apple/login', token, { email: 'a@example.com', password: 'pw' });
  await app.api('/api/apple/code', token, { code: '123456' });
  const session = await app.session({ device: { platform: 'android', serialNumber: 'ANDROID_FIXTURE', vendorId: 0x18d1, productId: 0x4ee7 } });
  const browser = await peer(t, session, { platform: 'android', serialNumber: 'ANDROID_FIXTURE', vendorId: 0x18d1, productId: 0x4ee7 });
  const reply = await browser.service({ service: 'wdaSign' });
  assert.deepEqual(reply, { ok: false, error: 'WDA signing is for iOS devices only' });
  assert.equal((await app.api(`/api/sessions/${session.id}/wda.ipa`, session.token)).status, 404);
});
