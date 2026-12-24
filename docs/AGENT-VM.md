# Isolated Claude Code (optional)

`claude-vm` runs Claude Code in a throwaway virtual machine, on a copy of the project. Plain `claude`,
OpenCode and T3 Code's own Claude work as before, without isolation. Use it for unknown repos, CTF
files, malware, and runs with `--dangerously-skip-permissions`.

    cd ~/Repos/some-project
    claude-vm                                      # arguments go to claude
    claude-vm --dangerously-skip-permissions       # reasonable here
    claude-vm --allow github.com --allow ctf.example.com:31337
    claude-vm --internet                           # every public address
    claude-vm --shell                              # a shell instead of Claude

Declared in `apps/agent-vm.nix`, the parts are in `pkgs/claude-vm/`.

## First use

It needs its own login, a long-lived token for your subscription that can only use the model:

1. `claude setup-token` and copy the token it prints.
2. `cd /etc/nixos && sops secrets/claude.yaml`, replace `unset` with the token, save.
3. `rebuild`

The first start after an update packs the VM's system (2.8 GB in `~/.cache/claude-vm`), which takes
one to three minutes.

## The project goes in as a copy and comes back as branches

- **In:** everything git tracks, including uncommitted changes, and new files git does not ignore.
  Ignored files such as `.env` stay out, and so do submodules. The history of the current branch goes
  along, remotes and git credentials do not.
- **Back:** each branch in the VM becomes `sandbox/<session>/<branch>` in your repository.
  Uncommitted changes are committed first. Nothing is checked out, and your files, index and branches
  are not touched. A folder that is not a git repository gets a copy next to it instead,
  `<folder>-sandbox-<session>/<branch>`.
- **Review** with the `git diff` command it prints, then `git merge` or `git cherry-pick`. It names
  changed files that tools load by themselves (`.envrc`, `flake.nix`, `.claude/`, `CLAUDE.md`, ...).
- Delete the branches when done: `git branch -D $(git branch --list --format='%(refname:short)' 'sandbox/*')`.

The machine is deleted afterwards, including Claude's history. If it crashes or the result cannot be
fetched, the session is kept and the next start tells you how to continue it (`--resume`).

## How it is isolated

- **No shared folders.** The VM gets a read-only image of its own system, an empty disk and the copy.
- **QEMU itself is locked in**: bubblewrap with an empty network namespace, no home directory, only
  `/dev/kvm`, and a system call filter. Someone who breaks out of the VM into QEMU has still nothing.
  Nested virtualization is off.
- **One way out**, a socket to the gateway (`pkgs/claude-vm/gateway`), a small program on this side:
  - It adds the Claude login to requests and drops any other login the VM sends.
  - It passes on only `/v1/messages`, and refuses requests that make Anthropic's servers fetch
    something for the VM: web search and fetch, remote MCP servers, images by URL. They work with
    `--internet`.
  - It reads `cache.nixos.org`, so `nix shell nixpkgs#...` works while everything else is closed.
  - It connects to hosts opened with `--allow` or `--internet`, but never to this machine, the LAN,
    Tailscale or ZeroTier, whatever name points there.
- **The result is data**: a git bundle of at most 2 GiB, checked by git before it is stored.

## Limits

- **Anthropic sees the project**, as with any Claude Code session, and the VM can use your Claude
  quota while it runs.
- **An opened host can receive data**, for example a push to someone else's GitHub repository.
- **The branches are untrusted until you have read them.** After a merge they run like any other code.
- The VM draws in your terminal, so it can send it any control sequence a program there could.
- A flaw in KVM or the processor could break the isolation. Keep the system updated.
- VPN targets such as Hack The Box machines are private addresses and therefore refused.
- It works in a terminal only, not as a provider in T3 Code.
- It uses 6 GiB of memory (`--memory`) and 4 processor threads.

## CTF skills

The skills from [ctf-skills](https://github.com/ljagiello/ctf-skills) are in the VM only. Each one
pre-approves Bash for itself, so they are kept out of normal `claude`. `ctf-similar-search` also
needs a Tavily API key and `--allow api.tavily.com`.

The input is pinned to one commit in `flake.nix`, so the weekly auto-update cannot bring in agent
instructions nobody has read. To update: read the changes upstream, change the commit in
`flake.nix`, then `rebuild`.
