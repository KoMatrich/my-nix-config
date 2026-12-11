// Tests for einfra-gate against a mock upstream that behaves like e-INFRA's
// LiteLLM: a per-key max_parallel_requests limit, answered with HTTP 429, a
// `rate_limit_type` header and a 5 hour `retry-after`.
//
//   node --test pkgs/einfra-gate/
import { test } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { createGate } from './gate.mjs';
import { render } from './top.mjs';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const LIMIT_MSG =
  'Rate limit exceeded for api_key: abc123. Limit type: max_parallel_requests. ' +
  'Current limit: 4, Remaining: 0. Limit resets at: 2026-12-11 04:19:21 UTC';

function startMock({ limit = 4, streamMs = 200, chunks = 4, stallAfterHeaders = false,
  rejectWith = null } = {}) {
  const state = { inflight: 0, max: 0, started: [], rejected: 0, aborted: 0, auths: [], hits: 0 };
  const server = http.createServer(async (req, res) => {
    state.hits++;
    if (req.method === 'GET') {
      res.writeHead(200, { 'content-type': 'application/json' });
      return res.end('{"data":[{"id":"m"}]}');
    }
    const parts = [];
    for await (const c of req) parts.push(c);
    const body = JSON.parse(Buffer.concat(parts).toString() || '{}');
    state.auths.push(req.headers.authorization);
    if (state.inflight >= limit) {
      state.rejected++;
      if (rejectWith) return rejectWith(res);
      res.writeHead(429, {
        'content-type': 'application/json',
        rate_limit_type: 'max_parallel_requests',
        'retry-after': '18000',
      });
      return res.end(JSON.stringify({ error: { message: LIMIT_MSG, type: 'throttling_error', param: null, code: '429' } }));
    }
    state.inflight++;
    state.max = Math.max(state.max, state.inflight);
    state.started.push(body.id);
    let closed = false;
    res.on('close', () => {
      if (closed) return;
      closed = true;
      state.inflight--;
      if (!res.writableFinished) state.aborted++;
    });
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.flushHeaders();
    if (stallAfterHeaders) return;
    for (let i = 0; i < chunks; i++) {
      await sleep(streamMs / chunks);
      if (closed) return;
      res.write(`data: {"id":"${body.id}","chunk":${i}}\n\n`);
    }
    res.end('data: [DONE]\n\n');
  });
  return new Promise((resolve) =>
    server.listen(0, '127.0.0.1', () =>
      resolve({ server, state, url: `http://127.0.0.1:${server.address().port}`,
        close: () => { server.closeAllConnections(); return new Promise((r) => server.close(r)); } })));
}

async function startGate(upstream, opts = {}) {
  const logs = [];
  const gate = createGate({
    upstream, slots: 4, idleMs: 5000, maxDurationMs: 30000, maxQueueMs: 30000,
    retryBaseMs: 20, retryMaxMs: 80, retryTotalMs: 10000,
    log: (e) => logs.push(e), ...opts,
  });
  await new Promise((r) => gate.server.listen(0, '127.0.0.1', r));
  return { gate, logs, url: `http://127.0.0.1:${gate.server.address().port}`,
    close: () => gate.close() };
}

function post(url, id, { auth = 'Bearer secret-token-1', signal, path = '/v1/chat/completions' } = {}) {
  return fetch(url + path, {
    method: 'POST', signal,
    headers: { 'content-type': 'application/json', authorization: auth },
    body: JSON.stringify({ id, model: 'kimi', stream: true, messages: [{ role: 'user', content: 'SECRET PROMPT' }] }),
  });
}

const drain = async (r) => (await r.text());

test('10 concurrent streams never exceed 4 upstream and all succeed', async () => {
  const m = await startMock(); const g = await startGate(m.url);
  try {
    const rs = await Promise.all(Array.from({ length: 10 }, (_, i) => post(g.url, i).then(async (r) => [r.status, await drain(r)])));
    assert.deepEqual(rs.map(([s]) => s), Array(10).fill(200));
    assert.ok(rs.every(([, b]) => b.includes('[DONE]')));
    assert.ok(m.state.max <= 4, `max in flight upstream was ${m.state.max}`);
    assert.equal(m.state.max, 4, 'should actually use all 4 slots');
    assert.equal(m.state.rejected, 0, 'gate must never forward a rejection');
  } finally { await g.close(); await m.close(); }
});

test('requests are served first come, first served', async () => {
  const m = await startMock({ streamMs: 100 }); const g = await startGate(m.url, { slots: 1 });
  try {
    const ps = [];
    for (let i = 0; i < 5; i++) { ps.push(post(g.url, i).then(drain)); await sleep(15); }
    await Promise.all(ps);
    assert.deepEqual(m.state.started, [0, 1, 2, 3, 4]);
  } finally { await g.close(); await m.close(); }
});

test('a client that leaves the queue is never sent upstream and frees no phantom slot', async () => {
  const m = await startMock({ streamMs: 300 }); const g = await startGate(m.url, { slots: 1 });
  try {
    const first = post(g.url, 'a').then(drain);
    await sleep(30);
    const ac = new AbortController();
    const queued = post(g.url, 'b', { signal: ac.signal }).catch((e) => e.name);
    await sleep(30);
    ac.abort();
    assert.equal(await queued, 'AbortError');
    await first;
    const r = await post(g.url, 'c');
    assert.equal(r.status, 200); await drain(r);
    assert.deepEqual(m.state.started, ['a', 'c']);
    assert.equal(g.gate.status().keys[Object.keys(g.gate.status().keys)[0]].inflight, 0);
  } finally { await g.close(); await m.close(); }
});

test('client abort mid-stream closes the upstream request and frees the slot', async () => {
  const m = await startMock({ streamMs: 2000, chunks: 20 }); const g = await startGate(m.url, { slots: 1 });
  try {
    const ac = new AbortController();
    const r = await post(g.url, 'a', { signal: ac.signal });
    const reader = r.body.getReader();
    await reader.read();
    ac.abort();
    await reader.read().catch(() => {});
    await sleep(100);
    assert.equal(m.state.aborted, 1, 'upstream saw the disconnect');
    const r2 = await post(g.url, 'b'); // must not wait for a leaked slot
    assert.equal(r2.status, 200);
    r2.body.cancel();
  } finally { await g.close(); await m.close(); }
});

test('upstream rejection (another user of the key holds a slot) is retried, client never sees 429', async () => {
  const m = await startMock({ limit: 3, streamMs: 150 }); // one slot taken elsewhere
  const g = await startGate(m.url, { slots: 4 });
  try {
    const rs = await Promise.all(Array.from({ length: 8 }, (_, i) => post(g.url, i).then(async (r) => [r.status, await drain(r)])));
    assert.deepEqual(rs.map(([s]) => s), Array(8).fill(200));
    assert.ok(m.state.rejected > 0, 'scenario must really trigger rejections');
    assert.ok(g.logs.some((e) => e.event === 'retry'));
  } finally { await g.close(); await m.close(); }
});

test('a 400 carrying the max_parallel_requests text is retried as well', async () => {
  const m = await startMock({ limit: 1, streamMs: 100, rejectWith: (res) => {
    res.writeHead(400, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ error: { message: LIMIT_MSG } }));
  } });
  const g = await startGate(m.url, { slots: 3 });
  try {
    const rs = await Promise.all([0, 1, 2].map((i) => post(g.url, i).then((r) => r.status)));
    assert.deepEqual(rs, [200, 200, 200]);
  } finally { await g.close(); await m.close(); }
});

test('other rate limits are passed through untouched', async () => {
  const m = await startMock({ limit: 0, rejectWith: (res) => {
    res.writeHead(429, { 'content-type': 'application/json', rate_limit_type: 'rpm', 'retry-after': '7' });
    res.end('{"error":{"message":"rpm limit"}}');
  } });
  const g = await startGate(m.url);
  try {
    const r = await post(g.url, 'a');
    assert.equal(r.status, 429);
    assert.equal(r.headers.get('retry-after'), '7');
    assert.equal(await r.text(), '{"error":{"message":"rpm limit"}}');
    assert.equal(m.state.hits, 1, 'no retry');
  } finally { await g.close(); await m.close(); }
});

test('after retryTotalMs a persistent parallel-limit rejection is returned to the client', async () => {
  const m = await startMock({ limit: 0 });
  const g = await startGate(m.url, { retryTotalMs: 200 });
  try {
    const r = await post(g.url, 'a');
    assert.equal(r.status, 429);
    assert.match(await r.text(), /max_parallel_requests/);
  } finally { await g.close(); await m.close(); }
});

test('chunks are streamed through, not buffered until the end', async () => {
  const m = await startMock({ streamMs: 1000, chunks: 5 }); const g = await startGate(m.url);
  try {
    const t0 = Date.now();
    const r = await post(g.url, 'a');
    const reader = r.body.getReader();
    await reader.read();
    assert.ok(Date.now() - t0 < 700, `first chunk took ${Date.now() - t0}ms`);
    await reader.cancel();
  } finally { await g.close(); await m.close(); }
});

test('an upstream that goes silent is cut off and its slot freed', async () => {
  const m = await startMock({ stallAfterHeaders: true }); const g = await startGate(m.url, { slots: 1, idleMs: 150 });
  try {
    const r = await post(g.url, 'a');
    await assert.rejects(drain(r));
    await sleep(50);
    assert.equal(g.gate.status().keys[Object.keys(g.gate.status().keys)[0]].inflight, 0);
    assert.ok(g.logs.some((e) => e.event === 'done' && e.outcome === 'idle-timeout'));
  } finally { await g.close(); await m.close(); }
});

test('waiting longer than maxQueueMs gives a clear 503', async () => {
  const m = await startMock({ streamMs: 600 }); const g = await startGate(m.url, { slots: 1, maxQueueMs: 100 });
  try {
    const first = post(g.url, 'a').then(drain);
    await sleep(20);
    const r = await post(g.url, 'b');
    assert.equal(r.status, 503);
    assert.match(await r.text(), /einfra-gate/);
    await first;
  } finally { await g.close(); await m.close(); }
});

test('model listing is not gated and /_gate/status reports the queue', async () => {
  const m = await startMock({ streamMs: 500 }); const g = await startGate(m.url, { slots: 1 });
  try {
    const busy = post(g.url, 'a').then(drain);
    const waiting = post(g.url, 'b').then(drain);
    await sleep(60);
    const models = await fetch(g.url + '/v1/models', { headers: { authorization: 'Bearer secret-token-1' } });
    assert.equal(models.status, 200);
    const s = await (await fetch(g.url + '/_gate/status')).json();
    const k = Object.values(s.keys)[0];
    assert.equal(s.slots, 1); assert.equal(k.inflight, 1); assert.equal(k.queued, 1);
    assert.ok(k.oldestWaitMs > 0);
    await Promise.all([busy, waiting]);
  } finally { await g.close(); await m.close(); }
});

test('the Authorization header is forwarded but neither tokens nor prompts are logged', async () => {
  const m = await startMock(); const g = await startGate(m.url);
  try {
    const r = await post(g.url, 'a', { auth: 'Bearer secret-token-1' }); await drain(r);
    assert.deepEqual(m.state.auths, ['Bearer secret-token-1']);
    const dump = JSON.stringify(g.logs);
    assert.ok(!dump.includes('secret-token-1'), 'token leaked into logs');
    assert.ok(!dump.includes('SECRET PROMPT'), 'prompt leaked into logs');
    assert.ok(g.logs.some((e) => e.event === 'done' && e.model === 'kimi' && e.status === 200));
  } finally { await g.close(); await m.close(); }
});

test('unreachable upstream gives a 502 and does not leak the slot', async () => {
  const g = await startGate('http://127.0.0.1:1', { slots: 1 });
  try {
    for (let i = 0; i < 3; i++) {
      const r = await post(g.url, i);
      assert.equal(r.status, 502);
      await drain(r);
    }
  } finally { await g.close(); }
});

// ---- /_gate/stats and einfra-gate-top ---------------------------------------
const getStats = async (url) => (await fetch(url + '/_gate/stats')).json();
const sumMin = (st, f) => st.minutes.reduce((a, m) => a + m[f], 0);

test('stats count calls, local waiting and peaks', async () => {
  const m = await startMock({ streamMs: 250 }); const g = await startGate(m.url);
  try {
    await Promise.all(Array.from({ length: 10 }, (_, i) => post(g.url, i).then(drain)));
    const st = await getStats(g.url);
    assert.equal(st.total.requests, 10);
    assert.equal(sumMin(st, 'requests'), 10, 'per-minute buckets add up to the total');
    assert.equal(st.minutes.length, 60);
    assert.ok(st.total.queued >= 6, `6 of 10 had to wait, saw ${st.total.queued}`);
    assert.ok(st.total.waitMs > 0 && st.total.maxWaitMs > 0);
    assert.equal(st.total.rejected, 0);
    assert.equal(st.total.failed, 0);
    assert.equal(st.peak.inflight, 4);
    assert.ok(st.peak.queued >= 5);
    assert.equal(st.slots, 4);
  } finally { await g.close(); await m.close(); }
});

test('stats count upstream rejections the gate absorbed', async () => {
  // upstream allows 1 although the gate lets 4 through: the other 3 get 429s
  const m = await startMock({ limit: 1, streamMs: 60 }); const g = await startGate(m.url);
  try {
    const rs = await Promise.all(Array.from({ length: 4 }, (_, i) => post(g.url, i).then(async (r) => [r.status, await drain(r)])));
    assert.deepEqual(rs.map(([s]) => s), [200, 200, 200, 200]);
    const st = await getStats(g.url);
    assert.ok(st.total.rejected >= 3, `rejections counted: ${st.total.rejected}`);
    assert.ok(st.total.hitLimit >= 3 && st.total.hitLimit <= 4);
    assert.equal(st.total.requests, 4);
    assert.equal(st.total.failed, 0);
  } finally { await g.close(); await m.close(); }
});

test('stats count timeouts as failures and clients leaving as aborts', async () => {
  const m = await startMock({ streamMs: 2000 }); const g = await startGate(m.url, { slots: 1, maxQueueMs: 100 });
  try {
    const first = post(g.url, 0).then(drain);
    await sleep(30);
    const late = await post(g.url, 1); assert.equal(late.status, 503); await drain(late);
    const ac = new AbortController();
    const gone = post(g.url, 2, { signal: ac.signal }).catch(() => {});
    await sleep(30); ac.abort(); await gone;
    await first;
    const st = await getStats(g.url);
    assert.equal(st.total.failed, 1, 'queue timeout');
    assert.equal(st.total.aborted, 1, 'client left');
  } finally { await g.close(); await m.close(); }
});

test('stats never contain tokens or prompts', async () => {
  const m = await startMock({ streamMs: 20 }); const g = await startGate(m.url);
  try {
    await post(g.url, 0).then(drain);
    const text = JSON.stringify(await getStats(g.url));
    assert.ok(!text.includes('secret-token') && !text.includes('SECRET PROMPT'));
  } finally { await g.close(); await m.close(); }
});

test('einfra-gate-top draws a frame with and without colour', () => {
  const minute = (o = {}) => ({ t: 0, requests: 0, queued: 0, waitMs: 0, maxWaitMs: 0, rejected: 0, hitLimit: 0, failed: 0, httpErrors: 0, aborted: 0, ...o });
  const calm = {
    uptimeS: 3700, slots: 4, peak: { inflight: 4, queued: 0 },
    keys: { abcd1234: { inflight: 1, queued: 0, oldestWaitMs: 0 } },
    total: minute({ requests: 50 }), minutes: Array.from({ length: 60 }, () => minute({ requests: 1 })),
  };
  assert.ok(render(calm).join('\n').includes('Not rate limited in the last hour'));

  const busy = { ...calm, total: minute({ requests: 100, queued: 40, rejected: 7, waitMs: 90000, maxWaitMs: 12000 }),
    minutes: Array.from({ length: 60 }, (_, i) => minute({ requests: 4, queued: i % 5 ? 0 : 2, rejected: i === 59 ? 3 : 0, waitMs: 1500 })) };
  const plain = render(busy, { now: 0 });
  const text = plain.join('\n');
  assert.ok(text.includes('waited for a slot') && text.includes('rejected'), text);
  assert.ok(text.includes('same API key'));
  const coloured = render(busy, { color: true, now: 0 });
  const strip = (s) => s.replace(/\x1b\[[0-9;]*m/g, '');
  assert.deepEqual(coloured.map(strip), plain, 'colour only adds escape codes, never changes the layout');
  const rows = plain.filter((l) => /^(calls|had to wait|e-INFRA)/.test(l) && /[\d)]$/.test(l));
  assert.ok(rows.length >= 3 && new Set(rows.map((l) => l.length)).size === 1, 'table columns line up');
});
