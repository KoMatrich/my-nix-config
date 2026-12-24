# Isolated Claude Code: `claude-vm` runs it in a throwaway virtual machine.
#
# Plain `claude` is not touched. The VM has its own kernel, Nix store and Nix
# daemon, no folder of this machine, and no network except a gateway process on
# this side, which adds the Claude login itself. It works on a copy of the
# project; the result comes back as git branches. Usage and limits:
# docs/AGENT-VM.md
#
#   pkgs/claude-vm/claude-vm.sh  launcher
#   pkgs/claude-vm/guest.nix     the system inside the VM
#   pkgs/claude-vm/gateway       what may leave the VM
{ config, lib, pkgs, ctf-skills, ... }:
let
  # What the VM never reaches, also not with --allow or --internet.
  nonPublicNets = [
    "0.0.0.0/8" "10.0.0.0/8" "100.64.0.0/10" "127.0.0.0/8" "169.254.0.0/16"
    "172.16.0.0/12" "192.0.0.0/24" "192.168.0.0/16" "198.18.0.0/15"
    "224.0.0.0/4" "240.0.0.0/4"
  ];

  # Prints the networks this machine is attached to right now, comma separated.
  #
  # Routes, not addresses: that covers Tailscale peers and attached networks
  # that use public addresses too. Anything wider than /8 is a VPN's default
  # route, not a network.
  #
  # The home's own public address is the router itself, which answers there
  # with its SSH and admin page when asked from inside. Only a server on the
  # internet can tell which address that is, so this asks one at every start.
  attachedNets = pkgs.writeShellScript "attached-nets" ''
    set -euo pipefail
    routes=$(
      ${pkgs.iproute2}/bin/ip -j -4 route show table all |
        ${pkgs.jq}/bin/jq -er '
          [.[].dst | select(. != "default")
            | select((split("/")[1] // "32" | tonumber) >= 8)]
          | unique | join(", ") | select(. != "")'
    )
    own_address=$(
      for url in https://1.1.1.1/cdn-cgi/trace https://api.ipify.org; do
        ${pkgs.curl}/bin/curl -4 -sS -m 5 "$url" 2>/dev/null |
          ${pkgs.gnugrep}/bin/grep -oE '^(ip=)?([0-9]{1,3}\.){3}[0-9]{1,3}$' && break
      done
    ) || {
      echo "no internet, so this network's public address is unknown and the router cannot be cut off" >&2
      exit 1
    }
    echo "$routes, ''${own_address#ip=}"
  '';

  ctfSkillNames = lib.attrNames (
    lib.filterAttrs (
      name: type: type == "directory" && builtins.pathExists "${ctf-skills}/${name}/SKILL.md"
    ) (builtins.readDir ctf-skills)
  );

  gateway = pkgs.buildGoModule {
    pname = "claude-vm-gateway";
    version = "1";
    src = ../pkgs/claude-vm/gateway;
    vendorHash = null; # standard library only
    env.CGO_ENABLED = 0;
  };

  guestSystem =
    (import "${config.nixpkgs.flake.source}/nixos/lib/eval-config.nix" {
      system = null;
      modules = [
        { nixpkgs.pkgs = pkgs; }
        (import ../pkgs/claude-vm/guest.nix {
          inherit ctf-skills ctfSkillNames;
          gatewayUrl = "http://10.0.2.2:8080";
          nixpkgsSource = config.nixpkgs.flake.source;
        })
      ];
    }).config.system.build.toplevel;

  guestClosure = pkgs.closureInfo { rootPaths = [ guestSystem ]; };
  guest = pkgs.linkFarm "claude-vm-guest" {
    system = guestSystem;
    closure = guestClosure;
  };

  # Runs in QEMU's own empty network namespace. The VM sees this loopback as
  # 10.0.2.2, and the gateway's socket is all there is on it.
  qemu = pkgs.writeShellScript "claude-vm-qemu" ''
    ${pkgs.socat}/bin/socat TCP-LISTEN:8080,bind=127.0.0.1,fork,backlog=128 UNIX-CONNECT:/run/vm/gateway.sock &
    ${pkgs.socat}/bin/socat UNIX-LISTEN:/run/vm/ssh.sock,fork TCP:127.0.0.1:2222 &
    exec ${pkgs.qemu_kvm}/bin/qemu-system-x86_64 "$@"
  '';
  # Only the programs QEMU needs, not the whole store of this machine.
  qemuStoreArgs = pkgs.runCommand "claude-vm-qemu-store-args" { } ''
    while read -r path; do
      printf -- '--ro-bind\0%s\0%s\0' "$path" "$path"
    done < ${pkgs.closureInfo { rootPaths = [ qemu ]; }}/store-paths > $out
  '';

  claudeVm = pkgs.writeShellApplication {
    name = "claude-vm";
    excludeShellChecks = [ "SC2030" "SC2031" ]; # exports meant for one subshell only
    runtimeInputs = with pkgs; [
      bubblewrap coreutils findutils gawk git gnugrep gnused nix openssh socat util-linux
    ];
    text =
      lib.replaceStrings
        [ "@guest@" "@gateway@" "@qemu@" "@qemuStoreArgs@" "@caBundle@" "@attachedNets@" "@nonPublicNets@" "@tokenFile@" "@packStore@" ]
        [
          "${guest}"
          "${gateway}"
          "${qemu}"
          "${qemuStoreArgs}"
          "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
          "${attachedNets}"
          (lib.escapeShellArg (lib.concatStringsSep ", " nonPublicNets))
          config.sops.secrets."claude/oauth_token".path
          (import "${config.nixpkgs.flake.source}/nixos/lib/erofs-store-image.nix" {
            hostPkgs = pkgs;
            storePaths = "<(cat ${guestClosure}/store-paths; echo ${guestClosure})";
            label = "nix-store";
            destination = ''"$image.tmp"'';
          })
        ]
        (builtins.readFile ../pkgs/claude-vm/claude-vm.sh);
  };
in
{
  # Token from `claude setup-token`; "unset" until you put yours in. Only the
  # gateway process reads it.
  sops.secrets."claude/oauth_token" = {
    sopsFile = ../secrets/claude.yaml;
    owner = config.local.user;
    mode = "0400";
  };

  home-manager.users.${config.local.user}.home.packages = [ claudeVm ];
}
