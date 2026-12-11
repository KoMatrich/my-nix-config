#!/usr/bin/env node
// einfra-gate: local proxy that keeps opencode inside e-INFRA's per-key
// max_parallel_requests limit by queueing instead of failing.
//
// Clients (opencode servers) talk to http://127.0.0.1:4141/v1 instead of
// https://llm.ai.e-infra.cz/v1 and keep sending their own Authorization
// header, so the gate stores no secret. See docs/EINFRA-GATE.md.
import http from 'node:http';
import https from 'node:https';
import crypto from 'node:crypto';
import { pathToFileURL } from 'node:url';

// Calls that count towards the limit; everything else (model lists, ...) is
// forwarded without waiting.
const GATED = /^\/(?:v1\/)?(?:chat\/completions|completions|responses|embeddings|messages)$/;
// Never copied between the two connections (we re-frame the body ourselves).
const HOP = new Set(['connection', 'keep-alive', 'proxy-connection', 'transfer-encoding',
  'te', 'trailer', 'upgrade']);

const sleep = (ms, signal) => new Promise((resolve, reject) => {
  if (signal?.aborted) return reject(signal.reason ?? new Error('aborted'));
  const t = setTimeout(() => { signal?.removeEventListener('abort', onAbort); resolve(); }, ms);
  const onAbort = () => { clearTimeout(t); reject(signal.reason ?? new Error('aborted')); };
  signal?.addEventListener('abort', onAbort, { once: true });
});

// FIFO counting semaphore whose waiters can leave the queue.
class Slots {
  constructor(n) { this.n = n; this.inflight = 0; this.queue = []; this.peakInflight = 0; this.peakQueued = 0; }

  acquire(signal) {
    return new Promise((resolve, reject) => {
      if (signal.aborted) return reject(signal.reason ?? new Error('aborted'));
      const entry = { since: Date.now(), resolve, signal };
      entry.onAbort = () => {
        const i = this.queue.indexOf(entry);
        if (i >= 0) this.queue.splice(i, 1);
        reject(signal.reason ?? new Error('aborted'));
      };
      signal.addEventListener('abort', entry.onAbort, { once: true });
      this.queue.push(entry);
      this.peakQueued = Math.max(this.peakQueued, this.queue.length);
      this.pump();
    });
  }

  pump() {
    while (this.inflight < this.n && this.queue.length) {
      const entry = this.queue.shift();
      entry.signal.removeEventListener('abort', entry.onAbort);
      this.inflight++;
      this.peakInflight = Math.max(this.peakInflight, this.inflight);
      let released = false;
      entry.resolve(() => {
        if (released) return;   // every exit path may call this; count once
        released = true;
        this.inflight--;
        this.pump();
      });
    }
  }

  snapshot() {
    return { inflight: this.inflight, queued: this.queue.length,
      oldestWaitMs: this.queue.length ? Date.now() - this.queue[0].since : 0 };
  }
}

// Counters for `einfra-gate-top` (/_gate/stats): totals since start plus
// per-minute buckets for the last hour. In memory only; a restart resets them.
//   requests   gated calls that finished (any outcome)
//   queued     of those, calls that waited >= QUEUED_MS for a local slot
//   waitMs     summed local queue wait (maxWaitMs: the longest single wait)
//   rejected   upstream max_parallel_requests rejections (the gate retried them)
//   hitLimit   calls that saw at least one such rejection
//   failed     calls that ended in a timeout/upstream error/queue timeout
//   httpErrors calls answered with an upstream 4xx/5xx passed through unchanged
//   aborted    calls the client gave up on
const QUEUED_MS = 100;
const BUCKET_MS = 60_000;
const BUCKETS = 60;
const blank = () => ({ requests: 0, queued: 0, waitMs: 0, maxWaitMs: 0, rejected: 0,
  hitLimit: 0, failed: 0, httpErrors: 0, aborted: 0 });

class Stats {
  constructor() { this.startedAt = Date.now(); this.total = blank(); this.buckets = new Map(); }

  bucket() {
    const id = Math.floor(Date.now() / BUCKET_MS);
    if (!this.buckets.has(id)) {
      this.buckets.set(id, blank());
      for (const old of this.buckets.keys()) if (old <= id - BUCKETS) this.buckets.delete(old);
    }
    return this.buckets.get(id);
  }

  add(field, n = 1) { this.total[field] += n; this.bucket()[field] += n; }

  rejected() { this.add('rejected'); }

  done({ outcome, status, queueMs, retries }) {
    this.add('requests');
    if (queueMs >= QUEUED_MS) this.add('queued');
    if (queueMs > 0) this.add('waitMs', queueMs);
    for (const b of [this.total, this.bucket()]) b.maxWaitMs = Math.max(b.maxWaitMs, queueMs);
    if (retries > 0) this.add('hitLimit');
    if (outcome === 'ok') { if (status >= 400) this.add('httpErrors'); }
    else if (outcome === 'client-abort' || outcome === 'left-queue') this.add('aborted');
    else this.add('failed');
  }

  snapshot(keys, slots, peak) {
    const nowId = Math.floor(Date.now() / BUCKET_MS);
    const minutes = [];
    for (let id = nowId - BUCKETS + 1; id <= nowId; id++) minutes.push({ t: id * BUCKET_MS, ...(this.buckets.get(id) ?? blank()) });
    return { startedAt: this.startedAt, uptimeS: Math.round((Date.now() - this.startedAt) / 1000), slots, keys,
      peak, total: this.total, minutes };
  }
}

const errorBody = (message, type) => JSON.stringify({ error: { message: `einfra-gate: ${message}`, type, param: null, code: null } });

function sendError(res, status, message, type) {
  if (res.headersSent) return res.destroy();
  const body = errorBody(message, type);
  res.writeHead(status, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body) });
  res.end(body);
}

async function readBody(stream, limit) {
  const parts = []; let size = 0;
  for await (const c of stream) {
    size += c.length;
    if (size > limit) throw Object.assign(new Error('body too large'), { code: 'TOO_LARGE' });
    parts.push(c);
  }
  return Buffer.concat(parts);
}

// e-INFRA answers 429 + `rate_limit_type: max_parallel_requests` (+ a useless
// 5 h retry-after); other LiteLLM setups have been seen using 400. The text is
// checked as a fallback.
function isParallelLimit(status, headers, body) {
  if (status !== 429 && status !== 400) return false;
  if (headers['rate_limit_type'] === 'max_parallel_requests') return true;
  return /Limit type:\s*max_parallel_requests/.test(body.toString('utf8', 0, 4096));
}

export function createGate(opts) {
  const cfg = {
    slots: 4, idleMs: 300_000, maxDurationMs: 3_600_000, maxQueueMs: 3_600_000,
    retryBaseMs: 500, retryMaxMs: 5_000, retryTotalMs: 1_800_000,
    maxBodyBytes: 128 * 1024 * 1024, log: (e) => console.log(JSON.stringify(e)),
    ...opts,
  };
  const upstream = new URL(cfg.upstream);
  const lib = upstream.protocol === 'https:' ? https : http;
  // No keep-alive: a reused socket the far end already closed would surface as
  // a spurious error, and a new TLS handshake is nothing next to an LLM call.
  const agent = new lib.Agent({ keepAlive: false });
  const keys = new Map();
  const stats = new Stats();
  const slotsFor = (id) => {
    if (!keys.has(id)) keys.set(id, new Slots(cfg.slots));
    return keys.get(id);
  };
  const log = (e) => cfg.log({ ts: new Date().toISOString(), ...e });

  function send(req, body, signal) {
    return new Promise((resolve, reject) => {
      const headers = {};
      for (const [k, v] of Object.entries(req.headers)) {
        if (!HOP.has(k) && k !== 'host' && k !== 'content-length' && k !== 'accept-encoding') headers[k] = v;
      }
      headers['accept-encoding'] = 'identity';   // raw bytes: no decompress/re-frame
      headers['content-length'] = body.length;
      const r = lib.request({
        protocol: upstream.protocol, hostname: upstream.hostname, port: upstream.port || undefined,
        method: req.method, path: req.url, headers, agent, signal,
      }, resolve);
      r.on('error', reject);
      r.end(body);
    });
  }

  const outHeaders = (h) => Object.fromEntries(Object.entries(h).filter(([k]) => !HOP.has(k)));

  // Streams the upstream response to the client. Resolves with the outcome.
  function pipeResponse(up, res, signal) {
    return new Promise((resolve) => {
      let idle; let max; let done = false;
      const finish = (outcome) => {
        if (done) return;
        done = true; clearTimeout(idle); clearTimeout(max);
        signal.removeEventListener('abort', onAbort);
        resolve(outcome);
      };
      const cut = (outcome) => { up.destroy(); res.destroy(); finish(outcome); };
      const onAbort = () => { up.destroy(); finish('client-abort'); };
      const arm = () => { clearTimeout(idle); idle = setTimeout(() => cut('idle-timeout'), cfg.idleMs); };
      signal.addEventListener('abort', onAbort, { once: true });
      max = setTimeout(() => cut('max-duration'), cfg.maxDurationMs);
      res.writeHead(up.statusCode, up.statusMessage, outHeaders(up.headers));
      res.flushHeaders();
      arm();
      up.on('data', arm);
      up.on('end', () => finish('ok'));
      // Upstream died mid-stream: sever the client so it sees a stream error
      // rather than a response that quietly stops.
      up.on('error', () => cut('upstream-error'));
      up.on('close', () => { if (!up.complete) cut('upstream-truncated'); });
      up.pipe(res);
    });
  }

  async function handle(req, res) {
    const path = req.url.split('?')[0];
    if (path === '/_gate/status') return sendJson(res, queueStatus());
    if (path === '/_gate/stats') return sendJson(res, statsSnapshot());

    const ac = new AbortController();
    // 'close' also fires after a normal finish, hence the writableFinished check.
    res.on('close', () => { if (!res.writableFinished) ac.abort(new Error('client-abort')); });

    let body;
    try { body = await readBody(req, cfg.maxBodyBytes); } catch (e) {
      return sendError(res, e.code === 'TOO_LARGE' ? 413 : 400, `cannot read request: ${e.message}`, 'gate_error');
    }

    const gated = req.method === 'POST' && GATED.test(path);
    const auth = req.headers.authorization ?? '';
    const key = auth ? crypto.createHash('sha256').update(auth).digest('hex').slice(0, 8) : 'anon';
    let model;
    if (gated) { try { model = JSON.parse(body.toString('utf8')).model; } catch { /* not JSON: pass through */ } }

    const t0 = Date.now();
    let release = () => {};
    if (gated) {
      const waitLimit = AbortSignal.timeout(cfg.maxQueueMs);
      try {
        release = await slotsFor(key).acquire(AbortSignal.any([ac.signal, waitLimit]));
      } catch {
        const outcome = ac.signal.aborted ? 'left-queue' : 'queue-timeout';
        stats.done({ outcome, queueMs: Date.now() - t0, retries: 0 });
        log({ event: 'done', key, model, outcome, queueMs: Date.now() - t0 });
        if (ac.signal.aborted) return;
        return sendError(res, 503, `waited ${Math.round(cfg.maxQueueMs / 1000)}s for a free slot`, 'gate_timeout');
      }
    }
    const queueMs = Date.now() - t0;
    const t1 = Date.now();
    let status; let outcome; let retries = 0;
    try {
      for (;;) {
        let up;
        try { up = await send(req, body, ac.signal); } catch (e) {
          if (ac.signal.aborted) { outcome = 'client-abort'; return; }
          outcome = 'upstream-unreachable';
          return sendError(res, 502, `cannot reach upstream: ${e.code ?? e.message}`, 'gate_upstream_error');
        }
        status = up.statusCode;
        if (gated && (status === 429 || status === 400)) {
          const small = await readBody(up, 65536).catch(() => null);
          const limited = small && isParallelLimit(status, up.headers, small);
          if (limited) stats.rejected();
          if (limited && Date.now() - t1 < cfg.retryTotalMs) {
            retries++;
            if (retries === 1 || retries % 10 === 0) log({ event: 'retry', key, model, attempt: retries });
            const wait = Math.min(cfg.retryMaxMs, cfg.retryBaseMs * 2 ** Math.min(retries, 10));
            try { await sleep(wait * (0.5 + Math.random() / 2), ac.signal); } catch { outcome = 'client-abort'; return; }
            continue;
          }
          if (small) {   // some other 429/400: hand it to the client unchanged
            res.writeHead(status, outHeaders(up.headers));
            res.end(small);
            outcome = 'ok';
            return;
          }
          up.destroy();
          return sendError(res, 502, 'unreadable upstream error', 'gate_upstream_error');
        }
        outcome = await pipeResponse(up, res, ac.signal);
        return;
      }
    } finally {
      release();
      if (gated) stats.done({ outcome, status, queueMs, retries });
      if (gated || outcome) {
        log({ event: 'done', key, model, status, outcome, retries, queueMs, upstreamMs: Date.now() - t1 });
      }
    }
  }

  function queueStatus() {
    const out = {};
    for (const [id, s] of keys) out[id] = s.snapshot();
    return { slots: cfg.slots, keys: out };
  }
  function statsSnapshot() {
    const peak = { inflight: 0, queued: 0 };
    for (const s of keys.values()) {
      peak.inflight = Math.max(peak.inflight, s.peakInflight);
      peak.queued = Math.max(peak.queued, s.peakQueued);
    }
    return stats.snapshot(queueStatus().keys, cfg.slots, peak);
  }
  function sendJson(res, obj) {
    const body = JSON.stringify(obj);
    res.writeHead(200, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body) });
    res.end(body);
  }

  const server = http.createServer((req, res) => {
    handle(req, res).catch((e) => {
      log({ event: 'error', message: String(e?.message ?? e) });
      sendError(res, 500, 'internal error', 'gate_error');
    });
  });
  server.requestTimeout = 0;   // request bodies can be slow on a busy machine; the queue is bounded elsewhere

  return {
    server, status: queueStatus,
    close: () => new Promise((resolve) => {
      server.closeAllConnections();
      server.close(() => resolve());
    }),
  };
}

// ---- command line -----------------------------------------------------------
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const env = process.env;
  const num = (name, dflt) => (env[name] ? Number(env[name]) : dflt);
  const gate = createGate({
    upstream: env.GATE_UPSTREAM ?? 'https://llm.ai.e-infra.cz',
    slots: num('GATE_SLOTS', 4),
    idleMs: num('GATE_IDLE_MS', 300_000),
    maxDurationMs: num('GATE_MAX_DURATION_MS', 3_600_000),
    maxQueueMs: num('GATE_MAX_QUEUE_MS', 3_600_000),
    retryTotalMs: num('GATE_RETRY_TOTAL_MS', 1_800_000),
  });
  const host = env.GATE_HOST ?? '127.0.0.1';
  const port = num('GATE_PORT', 4141);
  gate.server.listen(port, host, () => console.log(JSON.stringify({ event: 'listening', host, port, upstream: env.GATE_UPSTREAM ?? 'https://llm.ai.e-infra.cz', slots: num('GATE_SLOTS', 4) })));
  gate.server.on('error', (e) => { console.error(JSON.stringify({ event: 'fatal', message: e.message })); process.exit(1); });
  for (const sig of ['SIGTERM', 'SIGINT']) process.on(sig, () => { gate.close().then(() => process.exit(0)); setTimeout(() => process.exit(0), 3000).unref(); });
}
