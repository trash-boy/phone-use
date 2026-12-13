import test from 'node:test';
import assert from 'node:assert/strict';
import { fleetNetwork } from './fleet-network.mjs';

export function fleetFaultCases(context) {
  const open = (t, options) => fleetNetwork(t, context().browser, context().base, options);
  for (const mode of ['hang','body','html','invalid']) {
    test(`fleet fault: ${mode} snapshot preserves known stops and recovers polling`, async t => {
      const {page,set,state,advance,stop,submit,input,selected} = await open(t,{waiting:true});
      await selected.check();
      await input.fill('inspect');
      assert.ok(await submit.isEnabled());
      await set({mode});
      await advance(7400);
      assert.equal(await page.locator('.fleet-card').count(),2);
      assert.ok(await selected.isChecked());
      assert.ok(await page.locator('.stale-banner').isVisible());
      assert.ok(await submit.isDisabled());
      assert.ok(await page.locator('.fleet-confirm button').first().isDisabled());
      assert.ok(await stop.isEnabled());
      await input.press('Control+Enter');
      assert.equal((await state()).submissions.length,0);
      if (['hang','body'].includes(mode)) assert.ok((await state()).aborted.includes('/api/fleet'));
      await set({mode:'ok'});
      await advance(3000);
      assert.ok(await submit.isEnabled());
      assert.ok(await selected.isChecked());
      assert.equal(await page.locator('.stale-banner').count(),0);
    });
  }
  test('fleet fault: a suspended tab cannot submit or confirm from an expired snapshot', async t => {
    const {page,set,stop,submit,selected,input,state} = await open(t,{waiting:true});
    await selected.check();
    await input.fill('inspect');
    await set({mode:'hang'});
    await page.clock.fastForward(9000);
    assert.equal((await state()).aborted.length,0,'the pending poll has not timed out yet');
    assert.ok(await page.locator('.status-pill.error').isVisible());
    assert.ok(await submit.isDisabled());
    assert.ok(await page.locator('.fleet-confirm button').first().isDisabled());
    assert.ok(await stop.isEnabled());
    await input.press('Control+Enter');
    assert.equal((await state()).submissions.length,0);
  });
  test('fleet fault: logout aborts pending downloads without retaining old cards', async t => {
    const {page,set,state,advance} = await open(t);
    await set({revision:1,image:'hang'});
    await advance(2100);
    await page.getByRole('button',{name:/退出|Sign out/}).click();
    await advance(50);
    assert.equal(await page.locator('.fleet-card').count(),0);
    assert.deepEqual((await state()).aborted,['/api/sessions/s1/frame.jpg']);
  });
  for (const legacy of [false,true]) {
    test(`fleet fault: a stalled ${legacy ? 'legacy stop' : 'stop-all body'} can be retried explicitly`, async t => {
      const {page,set,state,advance,stop} = await open(t,{legacy,waiting:legacy,stop:legacy?'hang':'body'});
      await stop.click();
      await set({registrations:0});
      await advance(5400);
      assert.equal((await state()).stops,1);
      assert.ok((await state()).aborted.some(path=>path.endsWith(legacy?'/stop':'/stop-all')));
      assert.ok(await stop.isEnabled());
      const warn = page.locator('.fleet-command [role=alert]');
      assert.match(await warn.innerText(),legacy ? /未确认|unconfirmed/ : /结果未知|outcome is unknown/);
      await set({stop:'ok'});
      await stop.click();
      await advance(100);
      assert.equal((await state()).stops,2);
      if (!legacy) assert.equal(await warn.count(),0);
    });
  }
  test('fleet fault: timed out submission is not replayed and retains emergency stop', async t => {
    const {input,submit,stop,state,advance,selected,page} = await open(t,{registrations:0,submit:'hang'});
    await selected.check();
    await input.fill('inspect once');
    await submit.click();
    await advance(46000);
    assert.equal((await state()).submissions.length,1);
    assert.ok((await state()).aborted.includes('/api/fleet/tasks'));
    assert.equal(await input.inputValue(),'');
    assert.ok(await stop.isEnabled());
    assert.match(await page.locator('.fleet-command [role=alert]').innerText(),/结果未知|unknown/i);
  });
  test('fleet fault: one in-flight download per physical phone, supersession and removal cancel it', async t => {
    const {page,set,state,advance} = await open(t);
    await set({revision:1,image:'hang'});
    await advance(6200);
    assert.deepEqual((await state()).frames,[['/api/sessions/s1/frame.jpg','"frame-1"']]);
    await set({revision:2});
    await advance(2100);
    assert.equal((await state()).frames.length,2);
    assert.deepEqual((await state()).aborted,['/api/sessions/s1/frame.jpg']);
    await set({session:'s3',revision:1,image:'body'});
    await advance(2100);
    assert.equal((await state()).aborted.length,2);
    assert.deepEqual((await state()).frames.at(-1),['/api/sessions/s3/frame.jpg','"frame-1"']);
    await set({removed:true});
    await advance(2100);
    assert.equal((await state()).aborted.length,3);
    assert.equal(await page.locator('.fleet-card').count(),0);
  });
  test('fleet fault: frame deadline permits retry and rejects stale or missing ETags', async t => {
    const {page,set,state,advance} = await open(t);
    const image = page.locator('.fleet-frame img');
    await set({revision:1,image:'body'});
    await advance(10400);
    assert.ok((await state()).aborted.includes('/api/sessions/s1/frame.jpg'));
    assert.equal((await state()).frames.length,2);
    await set({revision:2,image:'wrong'});
    for (const mode of ['wrong','untagged','changed']) {
      await set({image:mode});
      await advance(2100);
      assert.ok(await image.isHidden());
    }
    await set({image:'ok'});
    await advance(2100);
    assert.ok(await image.isVisible());
    const good = await image.getAttribute('src');
    assert.ok(good.startsWith('blob:'));
    await set({revision:3,image:'wrong'});
    await advance(2100);
    assert.equal(await image.getAttribute('src'),good);
    assert.ok(await page.locator('.frame-stale').isVisible());
    await set({image:'ok'});
    await advance(2100);
    assert.notEqual(await image.getAttribute('src'),good);
    assert.equal(await page.locator('.frame-stale').count(),0);
  });
}
