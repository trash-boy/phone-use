// Local fault injection with synthetic browser executors and isolated runtime directories.
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdir, mkdtemp, readFile, rm, rmdir } from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { contract, harness, modelCompletion, modelReplyTask, peer, ready, token, until } from './helpers/rust-gateway.mjs';

async function sandbox(t) {
  // Keep socket paths below the platform's sockaddr_un length limit.
  const dir = await mkdtemp('/tmp/pu-test-');
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

for (const backend of ['cc', 'codex']) {
  contract(`${backend} requires live health for single, message and fleet starts before any device operation`, async t => {
    const dir = await sandbox(t);
    const socket = path.join(dir, 'planner.sock');
    const app = await harness(t, {
      LLM_BACKEND: backend, AI_OBSERVATION: 'image', CC_SOCKET: socket, CODEX_SOCKET: socket,
    });
    const s = await app.session();
    const phone = await peer(t, s);
    await ready(app, s);
    const session = `/api/sessions/${s.id}`;
    const config = async () => (await app.api('/api/config')).json();
    const start = () => app.api(session + '/tasks', s.token, { instruction:'open clock' });
    const assertRefused = async response => {
      assert.equal(response.status, 503);
      const r = await response.json();
      assert.equal(r.code, 'CAPABILITY_UNAVAILABLE');
      assert.equal(r.executionError.stage, 'preflight');
      assert.equal(r.executionError.delivery, 'not_sent');
      const fleet = await (await app.api('/api/fleet')).json();
      assert.equal(fleet.registeredTasks, 0);
      assert.equal(fleet.devices[0].task, null);
      assert.equal(fleet.devices[0].busy, false);
      assert.deepEqual((await (await app.api('/api/tasks/history')).json()).tasks, []);
      assert.deepEqual(phone.requests, []);
    };
    assert.equal((await config()).aiReady, false);
    await assertRefused(await start());
    await assertRefused(await app.api(session + '/messages', s.token, { instruction:'go home' }));
    await assertRefused(await app.api('/api/fleet/tasks', token, { sessions:[s.id], instruction:'open settings' }));
    // Health recovery must be visible to admission even while the UI has a cached failure.
    let health = true, probes = 0, plans = 0;
    const bridge = http.createServer((req, res) => {
      req.resume();
      res.setHeader('Content-Type', 'application/json');
      if (req.url === '/health') {
        probes++;
        return res.end(JSON.stringify({ok: typeof health === 'function' ? health() : health}));
      }
      if (req.url === '/plan') {
        plans++;
        return res.end(JSON.stringify({reply:{type:'done',message:'verified'}}));
      }
      res.end('{}');
    });
    bridge.listen(socket);
    await once(bridge,'listening');
    t.after(() => { bridge.closeAllConnections(); bridge.close(); });
    // The bridge disappears after registration and lease acquisition, just
    // before a direct command would normally skip the first model call.
    health = () => probes <= 2;
    const first = await start();
    assert.equal(first.status, 201);
    const id = (await first.json()).id;
    const snapshot = async () => (await (await app.api(session, s.token)).json()).task;
    await until(async () => (await snapshot())?.state === 'failed');
    assert.equal((await snapshot()).id, id);
    assert.equal(plans, 0);
    assert.deepEqual(phone.requests, []);
    await until(async () => (await (await app.api('/api/fleet')).json()).registeredTasks === 0);
    health = true;
    const second = await start();
    assert.equal(second.status, 201);
    await until(async () => (await snapshot())?.state === 'completed');
    assert.equal(plans, 1);
    assert.deepEqual(phone.requests.map(r=>r.op), ['launch_app','observe']);
    assert.equal((await config()).aiReady, true);
    health = false;
    const rejected = await start();
    assert.equal(rejected.status, 503, 'a previously healthy bridge cannot authorize a new task');
    assert.equal((await config()).aiReady, false);
    assert.deepEqual(phone.requests.map(r=>r.op), ['launch_app','observe']);
    assert.equal((await app.api('/api/fleet/stop-all',token,{})).status, 202);
  });
}

contract('stop-all supersedes a task waiting for a live planner probe', async t => {
  const dir = await sandbox(t);
  const socket = path.join(dir, 'waiting.sock');
  let pending;
  const bridge = http.createServer((req,res) => {
    req.resume();
    if (req.url === '/health') {
      pending = res;
      return;
    }
    res.end('{}');
  });
  bridge.listen(socket);
  await once(bridge, 'listening');
  t.after(() => { bridge.closeAllConnections(); bridge.close(); });
  const app = await harness(t, { LLM_BACKEND: 'cc', CC_SOCKET: socket, AI_OBSERVATION: 'image' });
  const s = await app.session();
  const phone = await peer(t, s);
  await ready(app, s);
  const opening = app.api(`/api/sessions/${s.id}/tasks`, s.token, { instruction: 'go home' });
  await until(() => !!pending);
  const stopped = await app.api('/api/fleet/stop-all',token,{});
  assert.equal(stopped.status, 202);
  assert.equal((await stopped.json()).stopRequested, 0, 'not registered during preflight');
  pending.end('{"ok":true}');
  assert.equal((await opening).status, 409, 'a late probe must not re-enable an old submission');
  assert.deepEqual(phone.requests, []);
  assert.deepEqual((await (await app.api('/api/tasks/history')).json()).tasks, []);
});

contract('a clean shutdown saves the final receipt after the short retry window and before a restart', async t => {
  const runtime = await sandbox(t);
  const blocked = path.join(runtime,'task-history-v1.tmp');
  const stateFile = path.join(runtime,'task-history-v1.json');
  const fixture = await modelReplyTask(t, async () => {
    // The nonterminal checkpoint has already committed. Block only the final atomic replacement.
    await mkdir(blocked);
    return modelCompletion(JSON.stringify({type:'done',message:'completed before storage returned'}));
  }, {RUNTIME_DIR:runtime, AI_OBSERVATION:'image'});
  await until(() => fixture.app.logs().includes('event=task_receipt_retry_deferred'), 750);
  const task = (await fixture.snapshot()).task;
  assert.equal(task.state, 'completed');
  assert.equal(task.persisted, false);
  assert.equal(JSON.parse(await readFile(stateFile,'utf8'))[0].state, 'thinking');
  await rmdir(blocked);
  const exit = once(fixture.app.process,'close',{signal:AbortSignal.timeout(10000)});
  fixture.app.process.kill('SIGTERM');
  assert.deepEqual(await exit,[0,null]);
  assert.equal(JSON.parse(await readFile(stateFile,'utf8'))[0].state, 'completed');
  const next = await harness(t,{RUNTIME_DIR:runtime,AI_OBSERVATION:'image'});
  const history = (await (await next.api('/api/tasks/history')).json()).tasks;
  assert.equal(history.length,1);
  assert.equal(history[0].id,task.id);
  assert.equal(history[0].state,'completed');
  assert.equal(history[0].interrupted,false);
  assert.equal(history[0].recoveryPending,undefined);
});
