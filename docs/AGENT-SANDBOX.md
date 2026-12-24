# Sandboxed Claude Code (optional)

`claude-sandboxed` runs Claude Code inside a bubblewrap sandbox. It is a second command: plain
`claude`, OpenCode and T3 Code's own Claude work as before, without a sandbox. Declared in
`apps/agent-sandbox.nix`, built with [agent-sandbox.nix](https://github.com/archie-judd/agent-sandbox.nix).

Use it for repos you don't trust, CTF files, and runs with `--dangerously-skip-permissions`.

    cd ~/Repos/some-project
    claude-sandboxed            # the first time: /login

It has its own config directory, `~/.claude-sandbox`, so its login, history and settings are
separate from `~/.claude`.

## What it can reach

| | |
|---|---|
| Writable | The directory you start it in, and `~/.claude-sandbox` |
| Readable | `~/.config/git/config`, the Nix store, a few files in `/etc` |
| Not there | The rest of `$HOME`, SSH keys and agent, `/run/secrets`, `/persist`, the Docker socket, sudo |
| Network | The public internet only. This machine, the LAN, Tailscale and ZeroTier are refused |
| Tools | Git, Node, Python and common CLI tools; anything else with `nix shell nixpkgs#...` |
| MCP servers | None. The user-wide ones from `apps/mcp.nix` are not passed in |

It can commit but not push, because it has no git credentials.

## Limits

- **The internet is open**, so an agent can send what it can read, i.e. the project, anywhere.
- It does not start without internet, and after a switch to another network it should be restarted
  (see below).
- Targets on a VPN, such as Hack The Box machines, are private addresses and therefore refused.
- **Files it writes in the project can run outside the sandbox later.** A changed `flake.nix` runs
  the next time direnv loads it, and a changed `package.json` script the next time you run it.
  Look at `git diff` before using an untrusted project normally. Git hooks are read-only for it.
- Start it in a project directory, not in `~`.

## How the network is cut off

agent-sandbox.nix only blocks this machine's `localhost` and has no option for the rest, so
`apps/agent-sandbox.nix` adds two parts:

1. **Firewall rules inside the sandbox** refuse every non-public address range, every network this
   machine is attached to at that moment, and this network's own public address. That last one is
   the router, which shows its SSH and admin page there when asked from inside. It is looked up at
   every start (`1.1.1.1`, else `api.ipify.org`), hence the restart after changing networks. DNS
   questions to a refused server go to `1.1.1.1` instead, so LAN and Tailscale names do not resolve.
2. **Host firewall rules for Nix builds** (`nix-public-only`, `nix-not-neighbours`). Nix builds
   started from the sandbox run outside it, and downloads get the real network. The rules cover
   **every Nix build on this machine**: sources cannot be fetched from the LAN, Tailscale or
   localhost. Binary caches are not affected. If you ever need such a source, use `builtins.fetchGit`
   or `builtins.fetchurl` without a hash, which run as you and not as a build.

If an agent-sandbox update stops using the wrapped programs, the build fails instead of opening the
network again.

Check part 2 after a rebuild (must print `refused`):

    nix build --impure --no-link --expr 'derivation { name = "lan-test"; system = "builtin";
      builder = "builtin:fetchurl"; url = "http://127.0.0.1:3773/"; outputHashMode = "flat";
      outputHashAlgo = "sha256"; outputHash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="; }' \
      2>&1 | grep -q 'hash mismatch' && echo REACHED || echo refused

## CTF skills

The skills from [ctf-skills](https://github.com/ljagiello/ctf-skills) are linked into
`~/.claude-sandbox/skills` only. Each one pre-approves Bash for itself, so they are kept out of
normal `claude`. `ctf-similar-search` also needs a Tavily API key.

The input is pinned to one commit in `flake.nix`, so the weekly auto-update cannot bring in agent
instructions nobody has read. To update: read the changes upstream, change the commit in
`flake.nix`, then `rebuild`.

## T3 Code

Add a second Claude provider instance in T3 Code's settings:

- Binary path: `claude-sandboxed`
- Home path: `~/.claude-sandbox`

Then pick that instance for a thread when you want the sandbox. Log in once from a terminal first.
T3 Code's own tools (preview, threads) are served on `localhost`, so they are missing there.
