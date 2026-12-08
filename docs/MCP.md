# MCP servers

Declared once in `apps/mcp.nix` and handed to each client directly, with no proxy in between:

- **Claude Code**: written into the user scope of `~/.claude.json` at activation
  (`home.activation.claudeMcpServers`), so every `claude` sees them, including T3 Code's
  bundled one. Servers added by hand with `claude mcp add -s user` are kept; ones removed from
  `apps/mcp.nix` are dropped on the next `rebuild`.
- **OpenCode**: `~/.config/opencode/mcp.json`, loaded via `OPENCODE_CONFIG` (set by the
  opencode wrapper in `home.nix`) and merged over the hand-kept `~/.config/opencode/opencode.json`.
- **T3 Code** runs the `claude` CLI, so it gets Claude Code's servers.

Check with `claude mcp list` and `opencode mcp list`.

Declared servers: `coldmailer`, `coolify-rw` (remote), `grafana` and `nixos` (local). `nixos` is
mcp-nixos (NixOS/Home Manager option and package search, version history) and needs no token.

## Adding a server

- Remote (HTTP): add it to `remote` in `apps/mcp.nix` with its URL and the sops key that holds
  the whole `Authorization` header value (`Bearer <token>`). Claude reads the header through a
  `headersHelper`, OpenCode through `{file:/run/secrets/...}`.
- Local (stdio): add a launcher to `local` that reads its token from `/run/secrets/mcp/<key>`
  into an environment variable and `exec`s the server.

Then add the token to the secrets file (below) and `rebuild`.

## Secrets (sops-nix)

`secrets/mcp.yaml` is encrypted with age for two recipients (`.sops.yaml`): your user key in
`~/.config/sops/age/keys.txt` (edit without root) and the SSH host key (sops-nix decrypts with
`/persist/etc/ssh/ssh_host_ed25519_key` at activation into `/run/secrets/mcp/*`, mode 0400, owned
by you). Tokens never enter the Nix store, a client config or argv.

    cd /etc/nixos && sops secrets/mcp.yaml        # edit, values stay encrypted on disk
    # or, with the bare token copied to the clipboard (never in argv or on screen):
    { printf 'Bearer '; wl-paste -n; } | jq -Rs . | sops set --value-stdin secrets/mcp.yaml '["mcp"]["coolify_authorization"]'
    rebuild

Back up `~/.config/sops/age/keys.txt`: without it (or root on this host) the file cannot be
edited. After changing recipients in `.sops.yaml`, run `sops updatekeys secrets/mcp.yaml`.

A new or replaced token for a remote server can be checked without printing it:

    sops decrypt --extract '["mcp"]["coolify_authorization"]' secrets/mcp.yaml \
      | { read -r h; curl -s -o /dev/null -w '%{http_code}\n' -H "Authorization: $h" https://coolify.destiler.io/api/v1/version; }
