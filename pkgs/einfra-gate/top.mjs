#!/usr/bin/env node
// einfra-gate-top: terminal view of how much einfra-gate is holding requests
// back. Reads http://127.0.0.1:4141/_gate/stats (override: GATE_URL or the first
// argument), redraws every second, `q` quits.
//
//   einfra-gate-top            live view
//   einfra-gate-top --once     print one frame and exit (also what a pipe gets)
import { pathToFileURL } from 'node:url';

const WINDOWS = [['5 min', 5], ['15 min', 15], ['60 min', 60]];
const BARS = '▁▂▃▄▅▆▇█';

const dur = (ms) => {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const s = ms / 1000;
  if (s < 60) return `${s < 10 ? s.toFixed(1) : Math.round(s)} s`;
  if (s < 3600) return `${Math.floor(s / 60)}m${String(Math.round(s % 60)).padStart(2, '0')}s`;
  return `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
};

const sum = (rows, f) => rows.reduce((a, r) => a + r[f], 0);
const maxOf = (rows, f) => rows.reduce((a, r) => Math.max(a, r[f]), 0);
const pct = (n, d) => (d ? `${Math.round((100 * n) / d)}%` : '-');

function sparkline(values) {
  const max = Math.max(...values);
  return values.map((v) => (v <= 0 ? '·' : BARS[Math.min(BARS.length - 1, Math.ceil((v / max) * BARS.length) - 1)])).join('');
}

// Pure: stats object (as served by /_gate/stats) -> lines of text.
export function render(st, { color = false, now = Date.now() } = {}) {
  const c = (code, s) => (color ? `\x1b[${code}m${s}\x1b[0m` : s);
  const bold = (s) => c('1', s);
  const dim = (s) => c('2', s);
  const hot = (n, s) => (n > 0 ? c('33', s) : s);
  const out = [];

  const keys = Object.entries(st.keys ?? {});
  const inflight = keys.reduce((a, [, k]) => a + k.inflight, 0);
  const queued = keys.reduce((a, [, k]) => a + k.queued, 0);
  const oldest = keys.reduce((a, [, k]) => Math.max(a, k.oldestWaitMs), 0);
  const slots = st.slots;
  const fill = Math.min(slots, inflight);

  out.push(`${bold('einfra-gate')}   up ${dur(st.uptimeS * 1000)}   ${dim(new Date(now).toTimeString().slice(0, 8))}`);
  out.push('');
  out.push(`slots   ${c('36', '█'.repeat(fill))}${dim('░'.repeat(slots - fill))}  ${inflight}/${slots} in flight` +
    `   ${hot(queued, `${queued} waiting`)}${queued ? ` (oldest ${dur(oldest)})` : ''}` +
    `   ${dim(`peak ${st.peak.inflight} running / ${st.peak.queued} waiting`)}`);
  out.push('');

  const rows = st.minutes;
  const cols = [...WINDOWS.map(([label, n]) => [label, rows.slice(-n)]), ['since start', [st.total]]];
  const w = 12;
  // A cell is text, or [text, true] to highlight it; pad first so colour codes don't skew the columns.
  const line = (label, cells) => `${label.padEnd(24)}${cells.map((x) => {
    const [t, h] = Array.isArray(x) ? x : [x, false];
    const padded = String(t).padStart(w);
    return h ? c('33', padded) : padded;
  }).join('')}`;
  out.push(dim(line('', cols.map(([label]) => label))));
  out.push(line('calls', cols.map(([, r]) => sum(r, 'requests'))));
  out.push(line('had to wait for a slot', cols.map(([, r]) => {
    const q = sum(r, 'queued'); return [`${q} (${pct(q, sum(r, 'requests'))})`, q > 0];
  })));
  out.push(line('  time spent waiting', cols.map(([, r]) => dur(sum(r, 'waitMs')))));
  out.push(line('  longest single wait', cols.map(([, r]) => dur(maxOf(r, 'maxWaitMs')))));
  out.push(line('e-INFRA said "too many"', cols.map(([, r]) => { const n = sum(r, 'rejected'); return [n, n > 0]; })));
  out.push(line('  calls affected', cols.map(([, r]) => sum(r, 'hitLimit'))));
  out.push(line('failed', cols.map(([, r]) => sum(r, 'failed'))));
  out.push(line('other upstream errors', cols.map(([, r]) => sum(r, 'httpErrors'))));
  out.push(line('abandoned by client', cols.map(([, r]) => sum(r, 'aborted'))));
  out.push('');

  const last60 = rows.slice(-60);
  const total60 = sum(last60, 'requests');
  const waited60 = sum(last60, 'queued');
  const rej60 = sum(last60, 'rejected');
  out.push(bold('last 60 minutes') + dim('  (one character per minute, oldest on the left)'));
  out.push(`calls     ${sparkline(last60.map((m) => m.requests))}`);
  out.push(`waited    ${sparkline(last60.map((m) => m.queued))}`);
  out.push(`rejected  ${sparkline(last60.map((m) => m.rejected))}`);
  out.push('');
  out.push(waited60 === 0 && rej60 === 0
    ? c('32', 'Not rate limited in the last hour.')
    : `In the last hour ${hot(waited60, `${waited60} of ${total60} calls (${pct(waited60, total60)})`)} waited for a slot, ` +
      `${dur(sum(last60, 'waitMs'))} in total; e-INFRA rejected ${hot(rej60, rej60)} times${rej60 ? ' (retried, clients never saw it)' : ''}.`);
  if (rej60 > 0 && waited60 < total60) out.push(dim('Rejections mean something else (another machine or session) is using the same API key.'));
  return out;
}

async function fetchStats(url) {
  const r = await fetch(`${url}/_gate/stats`, { signal: AbortSignal.timeout(2000) });
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
  return r.json();
}

async function main() {
  const args = process.argv.slice(2);
  const once = args.includes('--once') || !process.stdout.isTTY;
  const url = (args.find((a) => !a.startsWith('--')) ?? process.env.GATE_URL ?? 'http://127.0.0.1:4141').replace(/\/$/, '');
  const color = process.stdout.isTTY && !process.env.NO_COLOR;

  if (once) {
    try { console.log(render(await fetchStats(url), { color }).join('\n')); } catch (e) {
      console.error(`einfra-gate-top: cannot read ${url}/_gate/stats (${e.message}). Is the service running? systemctl --user status einfra-gate`);
      process.exit(1);
    }
    return;
  }

  const restore = () => { process.stdout.write('\x1b[?25h\x1b[?1049l'); };
  process.stdout.write('\x1b[?1049h\x1b[?25l');
  const quit = () => { restore(); process.exit(0); };
  process.on('SIGINT', quit); process.on('SIGTERM', quit);
  if (process.stdin.isTTY) {
    process.stdin.setRawMode(true); process.stdin.resume();
    process.stdin.on('data', (d) => { if (d.toString() === 'q' || d[0] === 3) quit(); });
  }
  const draw = async () => {
    let lines;
    try { lines = render(await fetchStats(url), { color }); } catch (e) {
      lines = [`cannot read ${url}/_gate/stats: ${e.message}`, '', 'Is the service running?  systemctl --user status einfra-gate'];
    }
    process.stdout.write(`\x1b[H\x1b[J${lines.join('\n')}\n\n${color ? '\x1b[2m' : ''}q to quit${color ? '\x1b[0m' : ''}`);
  };
  await draw();
  setInterval(draw, 1000);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
