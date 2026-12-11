# einfra-gate: request queue for the e-INFRA LLM endpoint

Local proxy (`pkgs/einfra-gate/`, service `einfra-gate` in `home.nix`) between opencode and
`https://llm.ai.e-infra.cz`. It keeps at most 4 requests in flight and makes the rest wait,
so opencode never meets the rate-limit error.

## Why

e-INFRA is a LiteLLM proxy that allows **4 parallel requests per API key**. A fifth gets, in
about 0.3 s, before any stream bytes:

```
HTTP 429
rate_limit_type: max_parallel_requests
retry-after: 18000                      <- 5 hours, meaningless for this limit
{"error":{"message":"Rate limit exceeded for api_key: ... Limit type: max_parallel_requests.
  Current limit: 4, Remaining: 0. ...","type":"throttling_error","param":null,"code":"429"}}
```

opencode 1.19.3 does not retry that (the 5 h `retry-after` is far beyond what it will wait),
ends the turn with an empty assistant message and no error, and goes idle. T3 Code never gets
an error event, so the run and its subagent node stay `running` forever. That is how threads
`5fe53684` and `0b59fdc1` froze on 2026-12-10. Every opencode server (one per T3 provider
session), subagent and title generator shares one key, so bursts above 4 are routine.
A streaming request holds its slot until the stream ends (measured: ~10 s for 400 tokens).

## How it works

```
opencode servers --> http://127.0.0.1:4141/v1 --> [queue, 4 slots per key] --> llm.ai.e-infra.cz
```

- Forwards method, path, headers and body unchanged. The client's own `Authorization` is passed
  through, so the gate holds no secret. Slots are per key (sha256 prefix, never logged).
- Only `POST` to `chat/completions`, `completions`, `responses`, `embeddings`, `messages` wait
  for a slot; `/v1/models` etc. pass straight through.
- FIFO queue. A request waits silently (no bytes sent) until a slot is free. A client that gives
  up (stop button) leaves the queue or aborts upstream and frees its slot at once.
- **Safety net**: another user of the same key can still take slots the gate cannot see. If
  upstream rejects with `rate_limit_type: max_parallel_requests` (or a 400/429 whose body says
  `Limit type: max_parallel_requests`) the gate retries with jittered backoff (0.5 s growing to
  5 s, up to 30 min) and ignores `retry-after`. Other rate limits (rpm, tpm, budget) are passed
  through unchanged.
- Upstream silent for 5 min, or a stream longer than 1 h, is cut and the slot freed. A request
  waiting for a slot for more than 1 h gets a 503 `einfra-gate: waited ...`.
- Logs go to the journal, one JSON line per request (model, queue wait, upstream time, status,
  outcome). No prompts, no tokens.

## Operating it

| | |
|---|---|
| Status | `curl -s 127.0.0.1:4141/_gate/status` (in flight, queued, oldest wait per key) |
| Statistics | `einfra-gate-top` (live terminal view, `q` quits; `--once` prints one frame). Raw JSON: `curl -s 127.0.0.1:4141/_gate/stats`. Counters are in memory and reset when the gate restarts. |
| Logs | `journalctl --user -u einfra-gate -f` |
| Restart | `systemctl --user restart einfra-gate`. **Cuts every generation in progress.** |
| Settings | `Environment=` in `home.nix`: `GATE_SLOTS` (4), `GATE_PORT` (4141), `GATE_IDLE_MS`, `GATE_MAX_QUEUE_MS`, `GATE_RETRY_TOTAL_MS`, `GATE_UPSTREAM` |
| Tests | `node --test pkgs/einfra-gate/gate.test.mjs` (also covers the statistics and the TUI frame) (mock LiteLLM, ~6 s; not run in the Nix build because they are timing-based) |

## opencode.json (hand-kept, not in Nix)

`~/.config/opencode/opencode.json`, provider `llm`:

```json
"options": {
  "baseURL": "http://127.0.0.1:4141/v1",
  "apiKey": "...unchanged...",
  "headerTimeout": false,
  "timeout": false
}
```

`headerTimeout` (default 300000) must be off: the gate sends nothing while a request is queued,
and opencode would abort and retry after 5 min. These keys are flat under `options` in opencode
1.19.3 (checked in the binary); newer docs show a `settings` block instead, so recheck after
upgrading opencode. opencode servers read the config at start, so restart them after changing it.

Rollback: set `baseURL` back to `https://llm.ai.e-infra.cz/v1`. If the gate is down, opencode
gets "connection refused" immediately (visible), not a hang.

## Limits of this fix

- A thread that already ended with an unreported error is not repaired: stop it and resend.
- Anything else that fails the same silent way would still leave a T3 thread `running`; the gate
  only removes this cause. Newer opencode (v2.x caps retries and honors `retry-after` up to 15
  min) and T3 Code (PR #3159 clears stale active turns) may fix the general problem.
- Tools outside this machine using the same key are invisible to the gate; the safety net
  covers them.
- The gate does not pick a fallback model; it only waits.

## Statistics (`einfra-gate-top`)
`einfra-gate-top` reads `/_gate/stats` once a second. Columns are the last 5, 15 and 60 minutes and
"since start" (the gate's start, not the machine's):

| Row | Meaning |
|---|---|
| calls | model calls that finished (any outcome) |
| had to wait for a slot | calls the gate held back ≥ 100 ms because all 4 slots were busy (the throttling you feel) |
| e-INFRA said "too many" | upstream `max_parallel_requests` rejections the gate swallowed and retried. Should stay near 0: it only happens when something else uses the same API key (another machine or session) |
| failed | queue timeout, upstream unreachable, idle/max-duration cut |
| other upstream errors | 4xx/5xx passed through to the client unchanged |
| abandoned by client | callers that gave up (stopped thread, closed session) |

Below the table, three sparklines show calls, waits and rejections per minute for the last hour, and a
one-line verdict says whether you were rate limited. No prompts or tokens are counted or shown.
