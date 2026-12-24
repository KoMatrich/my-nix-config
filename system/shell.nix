# Day-to-day tooling: zsh (+ oh-my-zsh), nh (nix helper) and shell aliases
# for the common operations. Run `cheat` for a quick in-terminal reference;
# the full command reference lives in docs/CHEATSHEET.md.
{ config, lib, pkgs, ... }:
let
  # Shared by the `gc` alias and the automatic clean timer so they can't
  # drift. --no-direnv: dev shell gcroots are managed by the 30-day timer
  # in apps/devshells.nix, not by nh's 7-day window.
  gcArgs = "--keep-since 7d --keep 5 --no-direnv";

  # Single source of truth: the shell aliases and the `cheat` help text are
  # both generated from this list, so the help cannot drift out of sync.
  aliasGroups = [
    {
      title = "System management";
      aliases = [
        # verify = true installs these as wrapper scripts (mkVerified below)
        # instead of plain aliases, so a switch that silently fails to land is
        # reported instead of exiting 0.
        { name = "rebuild"; cmd = "nice -n 19 nh os switch"; desc = "Apply config changes from /etc/nixos"; verify = true; }
        { name = "update"; cmd = "claude-desktop-bump; nice -n 19 nh os switch --update"; desc = "Update flake inputs + Claude Desktop, then rebuild"; verify = true; }
        # Weekly timer, system/autoupdate.nix. Applies on next boot.
        { name = "autoupdate-now"; cmd = "sudo systemctl start --no-block nixos-autoupdate.service && journalctl -fu nixos-autoupdate --since now"; desc = "Run the weekly flake update + build now and follow its log (Ctrl+C stops following, not the update)"; }
        { name = "autoupdate-status"; cmd = "systemctl list-timers nixos-autoupdate.timer --all --no-pager && systemctl status nixos-autoupdate --no-pager -n 25"; desc = "Next scheduled auto-update + result and log of the last one"; }
        { name = "gc"; cmd = "nice -n 19 nh clean all ${gcArgs}"; desc = "Delete old generations (keeps 7 days / last 5; dev shells expire separately after 30 days)"; }
        # No -f: docker asks for confirmation. No --volumes: unused volumes may hold data.
        { name = "docker-clean"; cmd = "docker system prune -a"; desc = "Remove unused Docker images, stopped containers, networks and build cache (keeps volumes; asks first)"; }
        # Power profiles go through power-profiles-daemon, whose polkit action
        # allows any active local session without a password - so these need no
        # sudo. system/power.nix follows the profile and applies the
        # max_perf_pct / no_turbo clamps these aliases used to write directly.
        # The same switch is in GNOME's Quick Settings as "Power Mode".
        { name = "cpu-mode"; cmd="powerprofilesctl get"; desc="Show the active power profile"; }
      ];
    }
    {
      title = "Dev shells (direnv)";
      aliases = [
        { name = "devshell-clean"; cmd = "systemctl --user start devshell-cleanup.service node-modules-cleanup.service && journalctl --user -u devshell-cleanup -u node-modules-cleanup --since -10min --no-pager"; desc = "Run the 30d shell / 60d node_modules cleanup now and show what was deleted"; }
      ];
    }
    {
      title = "ZFS health & snapshots";
      aliases = [
        { name = "zhealth"; cmd = "zpool status -x"; desc = "Pool health (silent = all good)"; }
        { name = "zsnaps"; cmd = "zfs list -t snapshot -o name,used,creation -s creation"; desc = "All snapshots, oldest first"; }
        { name = "zbackup-status"; cmd = "systemctl list-timers sanoid.timer 'syncoid-*' --all && zfs list -r -t snapshot -o name,creation zstorage/backup | tail -n 6"; desc = "Replication timers + latest backup snapshots on the SSD"; }
        # Normally triggered by plugging the drive in (system/usb-backup.nix).
        { name = "zbackup-usb"; cmd = "sudo systemctl start --no-block zbackup-usb.service && journalctl -fu zbackup-usb --since now"; desc = "Run the USB HDD backup now and follow its log (Ctrl+C stops following, not the backup)"; }
        { name = "zbackup-usb-status"; cmd = "systemctl status zbackup-usb --no-pager -n 25"; desc = "Result and log of the last USB HDD backup"; }
      ];
    }
  ];

  # Standalone scripts installed below; listed in `cheat` only.
  extraCommands = [
    { name = "fsdiff"; desc = "Every file on / that will be ERASED on next reboot"; }
    { name = "devshells"; desc = "List cached dev shells with last-used age and closure size"; }
    { name = "mkenvrc"; desc = "Create .envrc in the current project + direnv allow (makes its dev shell persistent)"; }
    { name = "mkflake"; desc = "Guided wizard: scaffold flake.nix (pick language + packages) + .envrc for a new project"; }
    { name = "pc-sleep"; desc = "Suspend now, ignoring stay-awake; wake with a Wake-on-LAN app on the phone (system/sleep.nix)"; }
    { name = "devport"; desc = "open/close <port|service|process> [tcp|udp], list, check: temporarily open a dev server port to the LAN; check shows what is listening and whether the LAN can reach it (system/firewall.nix)"; }
    { name = "zbackup-usb-age"; desc = "How old the USB HDD backup is (a daily reminder nags after 14 days)"; }
    { name = "gpu-driver-test"; desc = "NVIDIA open vs proprietary module test: power, CUDA, GL/Vulkan (docs/NVIDIA-OPEN-TEST.md)"; }
    { name = "iphone-backup"; desc = "Back up the iPhone to ~/Backups/iPhone over USB, or Wi-Fi if not plugged in (apps/iphone.nix)"; }
    { name = "iphone-wifi-sync"; desc = "on/off/status: allow Wi-Fi backups (run once with the phone on USB)"; }
    { name = "iphone-sync"; desc = "Copy new iPhone photos to ~/Pictures/<phone name> + daily backup; runs automatically every 30 min when the phone is reachable"; }
    { name = "t3-pair"; desc = "QR code to pair the phone with T3 Code over Tailscale; `t3-pair desktop` for the desktop app. A notification warns a week before a pairing expires"; }
    { name = "claude-vm"; desc = "Claude Code in a throwaway virtual machine on a copy of the project, no network but the Claude API; the result comes back as git branches (docs/AGENT-VM.md)"; }
    { name = "cheat"; desc = "This help"; }
  ];

  allAliases = lib.concatMap (g: g.aliases) aliasGroups;
  isVerified = a: a.verify or false;

  # A `nh os switch` that exits 0 is not proof that anything happened: on
  # 2026-08-06 a shadowed `sudo env` let nh report success three times without
  # ever creating a generation. So after running the command, compare the
  # system nh just built (its --out-link) against what is actually running.
  # This holds whether or not the rebuild changed anything, unlike a
  # before/after comparison — a no-op switch legitimately leaves
  # /run/current-system untouched. (This used to re-run `nix eval` on the flake
  # instead: a silent ~2 min full evaluation, never cached for a dirty tree,
  # that made every rebuild look hung after "Adding configuration to bootloader".)
  #
  # nix/nh are pinned to the system closure: running this from inside a
  # `nix develop` shell must not pick up that shell's toolchain.
  mkVerified = a: pkgs.writeShellScriptBin a.name ''
    PATH=${lib.makeBinPath [ config.programs.nh.package config.nix.package pkgs.coreutils ]}:$PATH

    # nh only asks for the sudo password at activation, i.e. after the whole
    # download + build. Walk away during that and the prompt times out, and
    # the rerun fetches everything again. So ask now, and keep the sudo
    # timestamp fresh in the background until the command is done.
    if ! sudo -v; then
      printf '\033[1;31m✗ %s: sudo authentication failed, nothing was run\033[0m\n' '${a.name}' >&2
      exit 1
    fi
    ( while sleep 60; do sudo -n -v 2>/dev/null || exit; done ) &
    keepalive=$!
    outdir=$(mktemp -d)
    trap 'kill "$keepalive" 2>/dev/null; rm -rf "$outdir"' EXIT

    ${a.cmd} --out-link "$outdir/result" "$@"
    status=$?

    want=$(readlink -e "$outdir/result" 2>/dev/null)
    have=$(readlink -f /run/current-system)

    # No result + non-zero status: nh already failed loudly, nothing to add.
    if [ -z "$want" ]; then
      [ "$status" -ne 0 ] && exit "$status"
      printf '\n\033[1;33m! %s: could not verify — nh produced no build result\033[0m\n' '${a.name}' >&2
      exit "$status"
    fi

    if [ "$want" != "$have" ]; then
      printf '\n\033[1;31m✗ %s did not land: /run/current-system does not match the config\033[0m\n' '${a.name}' >&2
      printf '    want: %s\n    have: %s\n' "$want" "$have" >&2
      printf '  If the command above looked successful, suspect a shadowed binary:\n' >&2
      printf '    ls -l ~/.local/bin/env && journalctl -t sudo --since -10min\n' >&2
      exit 1
    fi

    printf '\n\033[1;32m✓ %s landed: %s\033[0m\n' '${a.name}' "$have"
    exit "$status"
  '';

  pad = s: s + lib.strings.replicate (lib.max 1 (16 - lib.stringLength s)) " ";

  helpText = "Shell helpers from /etc/nixos/system/shell.nix (full docs: docs/CHEATSHEET.md)\n"
    + lib.concatMapStrings
      (g: "\n${g.title}\n" + lib.concatMapStrings
        (a: "  ${pad a.name}${a.desc}\n  ${pad ""}$ ${a.cmd}\n")
        g.aliases)
      aliasGroups
    + "\nCommands\n"
    + lib.concatMapStrings (c: "  ${pad c.name}${c.desc}\n") extraCommands;
in
{
  # nh = modern wrapper around nixos-rebuild / nix-collect-garbage with
  # diffs between generations and nicer output. clean.enable replaces the
  # old nix.gc setup (do not enable both).
  programs.nh = {
    enable = true;
    flake = "/etc/nixos";
    clean = {
      enable = true;
      extraArgs = gcArgs;
    };
  };

  # zsh as the login shell for all users (root included), with oh-my-zsh on
  # top. environment.shellAliases below flows into zsh automatically.
  programs.zsh = {
    enable = true;
    autosuggestions.enable = true; # grey inline suggestion from history, → accepts
    syntaxHighlighting.enable = true; # valid commands green, typos red
    ohMyZsh = {
      enable = true;
      theme = "robbyrussell";
      plugins = [
        "git" # gst / gco / gl / ... shortcuts
        "sudo" # press ESC twice to prepend sudo to the current/last command
        "extract" # extract <archive> handles any format
      ];
    };
    # nix-shell/nix develop exports TMPDIR pointing at a freshly-mktemp'd
    # dir and that value leaks into anything spawned from that shell
    # (a terminal opened from inside a devshell, a background tool). If
    # the owning shell later exits (or / gets rolled back to the blank
    # snapshot on next boot, see system/zfs.nix), the inherited TMPDIR
    # points at nothing, and the next nix-shell/nix develop fails trying
    # to mktemp a subdir inside it: "No such file or directory". Since
    # this runs on every new interactive shell it self-heals regardless
    # of which parent process left the stale value behind.
    interactiveShellInit = ''
      [[ -n "$TMPDIR" && ! -d "$TMPDIR" ]] && unset TMPDIR

      # zsh is configured here (NixOS), not in home-manager, so
      # programs.direnv's enableZshIntegration has nowhere to write its
      # hook - it only covers home-manager-managed shells. Hook it here.
      eval "$(direnv hook zsh)"
    '';
  };
  # z <fragment> / zi jump to frecently used directories (replaces the
  # oh-my-zsh "z" plugin, which would clash on the `z` command).
  programs.zoxide.enable = true;

  users.defaultUserShell = pkgs.zsh;

  # Verified entries ship as scripts in systemPackages below; aliasing them
  # here too would shadow those scripts and skip the check.
  environment.shellAliases = lib.listToAttrs
    (map (a: lib.nameValuePair a.name a.cmd)
      (lib.filter (a: !isVerified a) allAliases));

  environment.systemPackages = map mkVerified (lib.filter isVerified allAliases) ++ [
    # Quick reference for everything defined in this file.
    (pkgs.writeShellScriptBin "cheat" ''
      printf '%s' ${lib.escapeShellArg helpText}
    '')

    # Lists every file on / that is NOT persisted, i.e. everything that will
    # be erased on the next reboot. Run it before rebooting to catch state
    # you forgot to add to apps/impermanence.nix.
    (pkgs.writeShellScriptBin "fsdiff" ''
      zfs diff zroot/local/root@blank "$@" | grep -Ev '/tmp/' | less
    '')
  ];
}
