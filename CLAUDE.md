# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

NixOS system flake for host `BLACK-BOX` (single-user desktop/workstation, i5-9300H + NVIDIA PRIME). `networking.hostName` and the flake output name must both stay `BLACK-BOX` — `nh`/`nixos-rebuild` resolve the config by that name.

## Commands

| Command | What it does |
|---|---|
| `rebuild` | `nh os switch` — apply config changes live. Wraps the switch so a silent no-op (e.g. a shadowed `sudo env`, see Gotchas) is reported instead of exiting 0 — trust this wrapper's output over a bare exit code. |
| `nh os build` | Build the closure without switching — use this to check a change compiles before `rebuild`. |
| `update` | `claude-desktop-bump; nh os switch --update` — bump flake inputs and the in-repo Claude Desktop pin (`pkgs/claude-desktop/source.json`), then rebuild. Asks for the sudo password up front, like `rebuild`. |
| `autoupdate-now` | Run the weekly auto-update (`system/autoupdate.nix`) now: as the user, `nix flake update` + build, then `switch-to-configuration boot` (applies on next reboot) and commit `flake.lock` as `FEAT: auto flake update`. Skips with a notification if the tree is dirty, so keep `/etc/nixos` committed. |
| `nix flake check` | Validate the flake (evaluates the `nixosConfigurations.BLACK-BOX` output). |
| `gc` | `nh clean all --keep-since 7d --keep 5 --no-direnv` — prune old generations. Dev-shell GC roots are excluded and expire on their own 30-day timer (`apps/devshells.nix`). |
| `cheat` | In-terminal listing of every alias below, generated from the same source as `docs/CHEATSHEET.md` — the two cannot drift apart. |

There is no test suite or linter configured for this repo; correctness is "does it evaluate and does `nh os build` succeed." GitHub Actions (`.github/workflows/check.yml`) evaluates every push and builds the full system (incl. specialisations) on pull requests. Reproduce locally with `nix flake check`. `nix fmt <file>` formats with nixfmt (not yet applied repo-wide).

Aliases (`rebuild`, `update`, `gc`, `zhealth`, `zsnaps`, `zbackup-status`, `devshell-clean`, etc.) are all defined in one place, `system/shell.nix`, as a single `aliasGroups` list that generates both the real zsh aliases and the `cheat`/`docs/CHEATSHEET.md` text — add a new alias there, not directly in `.zshrc` or only in the docs.

## Architecture

**Module graph**: `flake.nix` defines one `nixosConfigurations.BLACK-BOX` output built from `configuration.nix`, which imports every other module by path, grouped by directory:
- `apps/*.nix` — optional software/features (steam, virtualization, llm, devshells, tailscale, ...)
- `desktop/*.nix` — desktop environment. GNOME is the only desktop (`gnome.nix`, imported via `desktop/default.nix`); Hyprland was removed. Add desktop-specific settings in `gnome.nix`, not in `configuration.nix`.
- `system/*.nix` — core OS behavior (zfs, firewall, power, sleep, shell, replication, zerotier, notify). `system/notify.nix` provides `notify-failure@%n.service` — add `systemd.services.<name>.onFailure = [ "notify-failure@%n.service" ];` to anything that should alert on failure. The user name is `config.local.user` (`system/user.nix`); use it instead of hardcoding `komatrich`.
- `home.nix` — home-manager config for user `komatrich`, imported via `home-manager.users.komatrich` in `configuration.nix` (it has no flake inputs in scope itself)

**llm-toolkit** (`pkgs/llm-toolkit/`, full docs in `docs/LLM-TOOLKIT.md`): a Rust workspace built by `package.nix` and run as the home-manager user service `llm-toolkit` (`home.nix`). One daemon hosts the e-INFRA request-queue `proxy` (port 4141) and the on-demand `ocr` queue (llama.cpp + PaddleOCR-VL, GPU with CPU fallback); `llm tui` shows both. It is the one place with real tests: unit tests run in the Nix build, the timing-based integration tests (`cargo test -p llm-proxy`) only in `nix-shell` there. The flake only sees git-tracked files, so `git add` new files in it before `rebuild`. The Node `pkgs/einfra-gate/` and Python `pkgs/local-ocr/` it replaces are kept only as a rollback path.

**Disk/impermanence model** ("erase your darlings" — full detail in `docs/DISK-LAYOUT.md`): root (`/`) is ZFS-rolled-back to an empty snapshot on every boot; only `/home`, `/persist`, `/nix` and `/games` survive. If a change needs a path outside `/home` to persist across reboots, add it to `apps/impermanence.nix` — find what needs persisting with the `fsdiff` alias. `/etc/nixos` itself lives on `/persist` (bind-mounted), which is why the git repo survives a reboot.

**Full-pool protection** (`system/disk-space.nix`): the initrd rollback first releases the 2G `zroot/reserved-boot`, `zfs-space-guard` restores it (and the manual 10G `zroot/reserved`) after boot, and the initrd has a passwordless emergency shell (`system/zfs.nix`). `~/.cache` and rootless Docker data are on unsnapshotted `zroot/local/{cache,docker}`.

**Two ZFS pools**: `zroot` (NVMe, the live system + `/home`/`/persist`) and `zstorage` (SATA SSD, Steam library + encrypted raw-send replica of `zroot/safe/{home,persist}` via sanoid/syncoid every 15 min, config in `system/replication.nix`). See `docs/DISK-LAYOUT.md` for the full redundancy/encryption model, `docs/RECOVERY.md` for disk-failure procedures, `docs/INSTALL.md` for a from-scratch reinstall.

**Flake inputs with non-obvious pinning** (see comments in `flake.nix` for the why on each):
- `nixpkgs-llama` deliberately does **not** follow the main `nixpkgs` — it needs a newer llama.cpp than `nixos-26.05` ships.
- `claude-code-nix` supplies an overlay (tracks upstream Claude Code releases faster than nixpkgs) applied in the `outputs` block of `flake.nix`.

**Secrets and MCP servers**: secrets live in `secrets/*.yaml`, encrypted with sops/age for the user key and the SSH host key (`.sops.yaml`), and are decrypted by sops-nix into `/run/secrets` at activation; never put a token in a `.nix` file. MCP servers for Claude Code/OpenCode/T3 are declared once in `apps/mcp.nix` (no ToolHive/gateway), see `docs/MCP.md`.

**Dev shells for other projects** (not this repo): `apps/devshells.nix` implements persistent nix-direnv dev shells with two independent cleanup timers (30-day shell expiry, 60-day `node_modules` expiry) that exist specifically because `nh clean`'s normal 7-day window would otherwise kill dev shells too aggressively. Onboarding a project is `mkflake` (new) or `mkenvrc` (existing `flake.nix`), not manual `.envrc` editing.

## Known gotchas

- **`nh` can use the wrong flake in an isolated/worktree run.** An inherited `NH_FLAKE=/etc/nixos` overrides the current directory, and that path may not exist inside the isolation, so a bare `nh os build` fails before evaluation even though the checkout has a valid `flake.nix`. Run `nh os build .` from the checkout root to select the current flake explicitly; diagnose with `nh os build --help`, which shows the effective `NH_FLAKE` value, instead of changing the user's environment.
- **`sudo env ...` used to silently no-op.** `environment.localBinInPath = true` puts `~/.local/bin` ahead of system bins, and sudo used to inherit that PATH, so a `~/.local/bin/env` (e.g. uv's PATH-setup snippet) ran instead of coreutils `env` and exited 0 without running the real command. sudo now has a fixed `secure_path` (`configuration.nix`), which closes both that and the privilege-escalation hole; `rebuild`/`update` still verify the generation actually landed, rather than trusting the exit code. If a switch "succeeds" but nothing changed, verify with `readlink -f /run/current-system` and check `sudo sh -c 'echo $PATH'`.
- **A project's own dev shell can shadow system-managed tools.** If a system tool (e.g. `claude`) looks stale right after a successful rebuild, run `command -v <tool>` — a `/nix/store/...` path not reached via `/etc/profiles/per-user/<user>/bin` means an active `nix develop`/direnv shell in some other project owns it, not `/etc/nixos`. Don't put system-wide tools in a project's own `devShells.default`.
- **Verify NixOS option/package names with the `nixos` MCP server** (mcp-nixos, declared in `apps/mcp.nix`) before writing them into `.nix` files — don't guess option paths. It searches the public index, so for this flake's pinned nixpkgs confirm with `nix eval --raw .#nixosConfigurations.BLACK-BOX.options.<path>.type.description` (or `.pkgs.<name>.version`).
- **Nix tooling on PATH**: `statix check <file>` (lints) and `deadnix <file>` (unused bindings) on touched files, `nix-diff` to explain why two derivations differ, `nvd`/`nix-tree` for closures. Claude Code gets `nil` LSP diagnostics on `.nix` files through the local `nil-lsp@black-box` plugin in `claude-plugins/` (registered once with `claude plugin marketplace add /etc/nixos/claude-plugins`).

## Commit style

Commits in this repo use a terse `FEAT: <short description>` subject line (no body, no conventional-commits scopes) — match this style rather than introducing a different convention.
