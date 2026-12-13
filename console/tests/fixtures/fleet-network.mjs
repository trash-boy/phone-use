// Controllable Fetch transport for the fleet page. A stuck adapter deliberately
// ignores abort so the UI must both abort the request and stop awaiting it.
export async function fleetNetwork(t, browser, base, initial = {}) {
  const page = await browser.newPage();
  t.after(() => page.close());
  page.setDefaultTimeout(10000);
  await page.clock.install();
  await page.addInitScript(initial => {
    localStorage.setItem('phone-use.access-token', JSON.stringify({token:'fixture', expiresAt:Date.now()+86400000}));
    const real = window.fetch.bind(window);
    const net = window.fleetTransport = {
      mode: 'ok', stop: 'ok', image: 'ok', submit: 'ok', polls: 0, stops: 0, submissions: [], frames: [],
      aborted: [], registrations: 1, epoch: 'before', revision: 0, session: 's1', ...initial,
    };
    const hang = () => new Promise(() => {});
    window.fetch = async (url, init) => {
      const path = new URL(url, location.href).pathname;
      if (!path.startsWith('/api/')) return real(url, init);
      init.signal?.addEventListener('abort', () => net.aborted.push(path), {once:true});
      if (path === '/api/fleet') {
        net.polls++;
        if (net.mode === 'hang') return hang();
        if (net.mode === 'body') return {status:200, json:hang};
        if (net.mode === 'html') return new Response('<html>maintenance</html>');
        if (net.mode === 'invalid') return Response.json({devices:[{}]});
        const phone = {id:net.session, deviceId:'d1', platform:'ios', ready:true};
        if (net.revision) Object.assign(phone, {
          frameRevision:net.revision, frameETag:`"frame-${net.revision}"`, frameAgeMs:0, frameFresh:true,
        });
        const waiting = {id:'s2', deviceId:'d2', platform:'ios', ready:true, task:{
          id:'job', state:'awaiting_confirmation', confirmation:{actionId:'a',tool:'phone_tap'},
        }};
        return Response.json({
          ...(net.legacy ? {} : {taskEpoch:net.epoch, registeredTasks:net.registrations}),
          devices:net.removed ? [] : net.waiting ? [phone,waiting] : [phone],
        });
      }
      if (path.endsWith('/frame.jpg')) {
        const tag = new Headers(init.headers).get('If-Match');
        net.frames.push([path,tag]);
        if (net.image === 'hang') return hang();
        if (net.image === 'changed') return new Response('',{status:412});
        const headers = new Headers({'Content-Type':'image/png'});
        if (net.image !== 'untagged') headers.set('ETag',net.image === 'wrong' ? '"other"' : tag);
        if (net.image === 'body') return {ok:true, headers, blob:hang};
        const png = atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=');
        return new Response(Uint8Array.from(png,c => c.charCodeAt(0)), {headers});
      }
      if (path.endsWith('/stop-all') || path.endsWith('/stop')) {
        net.stops++;
        if (net.stop === 'hang') return hang();
        if (net.stop === 'body') return {status:202, json:hang};
        if (net.legacy) return Response.json({id:'job',state:'stopped'});
        net.epoch = `after-${net.stops}`;
        return Response.json({taskEpoch:net.epoch,stopRequested:1}, {status:202});
      }
      if (path === '/api/fleet/tasks') {
        net.submissions.push(JSON.parse(init.body));
        if (net.submit === 'hang') return hang();
        return Response.json({results:[{session:net.session,ok:true}]});
      }
      throw new Error(`Unexpected request to ${path}`);
    };
  }, initial);
  await page.goto(base+'/console');
  await page.locator('.fleet-card').first().waitFor();
  await page.clock.pauseAt(await page.evaluate(() => Date.now()+60_000));
  const set = changes => page.evaluate(changes => Object.assign(window.fleetTransport, changes), changes);
  const state = () => page.evaluate(() => window.fleetTransport);
  const stop = page.locator('.fleet-command .danger');
  const submit = page.locator('.fleet-command button[type=submit]');
  const input = page.locator('#fleet-instruction');
  const selected = page.locator('.fleet-card input').first();
  const advance = ms => page.clock.runFor(ms);
  return {page, set, state, advance, stop, submit, input, selected};
}
