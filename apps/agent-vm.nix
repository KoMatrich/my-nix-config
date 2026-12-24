# Isolated Claude Code: `claude-vm` runs it in a throwaway virtual machine.
#
# The strict sibling of `claude-sandboxed` (agent-sandbox.nix). The VM has its
# own kernel, Nix store and Nix daemon, no folder of this machine, and no
# network except a gateway process on this side, which adds the Claude login
# itself. It works on a copy of the project; the result comes back as git
# branches. Usage and limits: docs/AGENT-SANDBOX.md
#
#   pkgs/claude-vm/claude-vm.sh  launcher
#   pkgs/claude-vm/guest.nix     the system inside the VM
#   pkgs/claude-vm/gateway       what may leave the VM
{ config, lib, pkgs, ctf-skills, ... }:
let
  networks = import ./agent-networks.nix { inherit pkgs; };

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
          "${networks.attachedNets}"
          (lib.escapeShellArg (lib.concatStringsSep ", " networks.nonPublicNets))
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
