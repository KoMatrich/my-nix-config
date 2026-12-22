# llm-toolkit on this machine

The daemon, its CLI/TUI and all behaviour documentation live in their own public repo:
**https://github.com/KoMatrich/llm-toolkit** (README = full docs, settings table, design notes).
This file only records how it is wired into this flake.

| Piece | Where |
|---|---|
| Source | the `llm-toolkit` flake input (`flake.nix`); overlay gives `pkgs.llm-toolkit`, `home-manager.sharedModules` gives `services.llm-toolkit` |
| Service | `services.llm-toolkit` in `home.nix` (systemd user unit `llm-toolkit`), plus `MemoryHigh=4G` / `MemoryMax=6G` and `Before=t3code.service` |
| llama.cpp | `/run/current-system/sw/bin/llama-server` (the CUDA build from `apps/llm.nix`) |
| API key | sops secret `llm/api_key` (`secrets/llm.yaml`, declared in `apps/llm.nix`), handed to the proxy as `proxy.apiKeyFile`. Edit with `sops secrets/llm.yaml` |
| OpenCode | the module installs the `ocr_image` / `ocr_pdf` plugin; `~/.config/opencode/opencode.json` stays hand-kept (see below) |
| CLI | `llm` (also linked into `~/.local/bin`); `local-ocr` is a wrapper for `llm ocr` |

## Working on it

- Change the code in `~/Repos/llm-toolkit`, push, then `nix flake update llm-toolkit` here and `rebuild`.
  To try local changes first: `nix flake lock --override-input llm-toolkit path:$HOME/Repos/llm-toolkit`
  (do not commit that lock). `update` and the weekly auto-update move the input to the newest `main`.
- Tests: `cd ~/Repos/llm-toolkit && nix develop -c cargo test --workspace` (unit tests also run in the Nix build).

## opencode.json

`~/.config/opencode/opencode.json` (hand-kept, not in Nix) needs
`provider.llm.options.baseURL = "http://127.0.0.1:4141/v1"` with `headerTimeout` and `timeout` off
(the proxy sends nothing while a request is queued, and opencode would otherwise abort after 5 min).
The real key is added by the proxy from the sops secret, so `options.apiKey` can be any placeholder
(`"sops"`): remove the real key from that file once the new generation is running. To bypass the proxy,
set `baseURL` to `https://llm.ai.e-infra.cz/v1` and put the real key back. If the daemon is down,
opencode gets "connection refused" immediately (visible), not a hang.

## What it replaced

The Node `einfra-gate` and the Python `local-ocr` (git history has them). The `einfra-gate` unit and
`einfra-gate-top` are gone: use `llm tui`; proxy error messages start with `llm-proxy:`.
