# The system inside the claude-vm virtual machine (apps/agent-vm.nix).
#
# It is started from a read-only store image plus an empty scratch disk and is
# deleted after the session, so nothing here needs to be kept safe from the
# agent: it has sudo.
{ gatewayUrl, ctf-skills, ctfSkillNames, nixpkgsSource }:
{ config, lib, pkgs, ... }:
let
  json = pkgs.formats.json { };

  # What a first start would otherwise ask for.
  claudeState = json.generate "claude.json" {
    hasCompletedOnboarding = true;
    bypassPermissionsModeAccepted = true;
    projects."/home/agent/project" = {
      hasTrustDialogAccepted = true;
      hasCompletedProjectOnboarding = true;
    };
  };

  instructions = pkgs.writeText "CLAUDE.md" ''
    # You are running in a throwaway virtual machine

    - `~/project` is a copy of the user's project. When the session ends, everything committed
      on any local branch, plus uncommitted changes that git does not ignore, goes back to the
      user as a branch to review. Everything else in this machine is deleted, so put anything
      worth keeping in `~/project`.
    - Changes inside git submodules do not go back.
    - The network is closed except for the Claude API and the Nix cache. The user can open more
      with `claude-vm --allow <host>[:port]` or `claude-vm --internet`. What is open is in
      `$CLAUDE_VM_ALLOWED`. If you need something that is not, say so instead of looking for a
      way around it.
    - Open hosts are reached through the HTTP proxy in `$https_proxy`; there is no DNS. Programs
      that do not know proxies, such as `nc` or pwntools, need `proxychains4 -q` in front.
    - You have `sudo`. There is no apt or brew. Get tools from Nix, which works without internet
      access: `nix shell nixpkgs#ghidra nixpkgs#foremost`, or for Python libraries
      `nix shell --impure --expr 'with import (builtins.getFlake "nixpkgs") {}; python3.withPackages (p: [ p.angr ])'`.
      Where a skill says `apt install X` or `pip install X`, do this instead, and never run
      `install_ctf_tools.sh`.
    - There are no git credentials and no remote: commit, but leave pushing to the user.
  '';

  # Prints everything new since the user's snapshot as a git bundle, or nothing.
  export = pkgs.writeShellApplication {
    name = "claude-vm-export";
    runtimeInputs = [ pkgs.git ];
    text = ''
      cd ~/project
      base=$(cat ~/.claude-vm-base)
      git symbolic-ref -q HEAD >/dev/null || git branch -f detached-head HEAD
      git add -A
      git diff --cached --quiet ||
        git commit -q --no-verify -m "Uncommitted changes at the end of the session"
      if [ -n "$(git rev-list -n1 --branches --not "$base")" ]; then
        git bundle create -q - --branches --not "$base"
      fi
      sync # the launcher just switches the machine off
    '';
  };

  import' = pkgs.writeShellApplication {
    name = "claude-vm-import";
    runtimeInputs = [ pkgs.git ];
    text = ''
      cat > ~/project.bundle
      git clone -q -b work ~/project.bundle ~/project
      rm ~/project.bundle
      git -C ~/project remote remove origin
      git -C ~/project rev-parse HEAD > ~/.claude-vm-base
      sync
    '';
  };
in
{
  system.stateVersion = lib.trivial.release;
  networking.hostName = "claude-vm";
  documentation.enable = false;

  # ---- Machine: QEMU "microvm" with virtio devices and nothing else ----
  boot = {
    loader.grub.enable = false;
    initrd = {
      availableKernelModules = lib.mkForce [ ];
      kernelModules = [ "virtio_mmio" "virtio_blk" "virtio_net" "virtio_rng" "ext4" "erofs" "overlay" ];
      includeDefaultModules = false;
    };
    kernelParams = [ "console=ttyS0" "panic=-1" ];
    # The session dies with the machine; make sure a crash ends it.
    kernel.sysctl = {
      "kernel.panic_on_oops" = 1;
      # Write to the disk within 2 s, for `claude-vm --resume` after a crash.
      "vm.dirty_expire_centisecs" = 100;
      "vm.dirty_writeback_centisecs" = 100;
    };
  };
  fileSystems = {
    "/" = {
      device = "/dev/disk/by-id/virtio-scratch";
      fsType = "ext4";
      autoFormat = true;
      options = [ "discard" "noatime" "commit=1" ]; # seconds, see dirty_expire above
    };
    "/nix/.ro-store" = {
      device = "/dev/disk/by-id/virtio-store";
      fsType = "erofs";
      options = [ "ro" ];
      neededForBoot = true;
    };
    "/nix/store" = {
      overlay = {
        lowerdir = [ "/nix/.ro-store" ];
        upperdir = "/nix/.rw-store/upper";
        workdir = "/nix/.rw-store/work";
      };
      neededForBoot = true;
    };
  };

  # ---- Network: 10.0.2.2 is the gateway socket, everything else is a dead end ----
  networking = {
    useDHCP = false;
    usePredictableInterfaceNames = false;
    interfaces.eth0.ipv4.addresses = [ { address = "10.0.2.15"; prefixLength = 24; } ];
    enableIPv6 = false;
    firewall.enable = false;
    proxy = {
      default = gatewayUrl;
      noProxy = "10.0.2.2,127.0.0.1,localhost";
    };
  };
  services.timesyncd.enable = false; # KVM provides the time
  programs.proxychains = {
    enable = true;
    package = pkgs.proxychains-ng;
    quietMode = true;
    proxies.gateway = {
      enable = true;
      type = "http";
      host = "10.0.2.2";
      port = 8080;
    };
  };

  # ---- Access: the launcher's key for this session, from the kernel command line ----
  services.openssh = {
    enable = true;
    hostKeys = [ { type = "ed25519"; path = "/etc/ssh/ssh_host_ed25519_key"; } ];
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
    };
  };
  users.users.agent = {
    isNormalUser = true;
    shell = pkgs.bashInteractive;
  };
  security.sudo.extraRules = [ { users = [ "agent" ]; commands = [ { command = "ALL"; options = [ "NOPASSWD" ]; } ]; } ];

  systemd.services = {
    claude-vm-setup = {
      requiredBy = [ "sshd.service" ];
      before = [ "sshd.service" ];
      serviceConfig.Type = "oneshot";
      script = ''
        mkdir -p /etc/ssh/authorized_keys.d
        for word in $(cat /proc/cmdline); do
          case $word in
            claude_vm.key=*) echo "ssh-ed25519 ''${word#*=}" > /etc/ssh/authorized_keys.d/agent ;;
          esac
        done
        chmod 644 /etc/ssh/authorized_keys.d/agent

        home=/home/agent
        if [ ! -e $home/.claude ]; then
          mkdir -p $home/.claude/skills
          cp ${claudeState} $home/.claude.json
          cp ${instructions} $home/.claude/CLAUDE.md
          ${lib.concatMapStrings (name: ''
            ln -s ${ctf-skills}/${name} $home/.claude/skills/${name}
          '') ctfSkillNames}
          chmod 600 $home/.claude.json
          chown -R agent:users $home/.claude $home/.claude.json
        fi
      '';
    };
    # Tell Nix what is in the store image.
    register-store = {
      wantedBy = [ "multi-user.target" ];
      before = [ "sshd.service" "nix-daemon.service" ];
      requiredBy = [ "sshd.service" ];
      serviceConfig.Type = "oneshot";
      script = ''
        for word in $(cat /proc/cmdline); do
          case $word in
            claude_vm.closure=*) ${config.nix.package}/bin/nix-store --load-db < "''${word#*=}/registration" ;;
          esac
        done
      '';
    };
  };

  # ---- Nix: its own daemon and store, packages through the gateway ----
  nixpkgs.flake.source = nixpkgsSource;
  nix = {
    channel.enable = false;
    settings = {
      experimental-features = [ "nix-command" "flakes" ];
      substituters = lib.mkForce [ "${gatewayUrl}/nix" ];
      trusted-users = [ "agent" ];
      flake-registry = "";
      warn-dirty = false;
    };
  };

  # ---- Claude Code ----
  environment = {
    enableAllTerminfo = true;
    variables = {
      ANTHROPIC_BASE_URL = gatewayUrl;
      # The gateway puts the real login in; this only stops Claude from asking.
      CLAUDE_CODE_OAUTH_TOKEN = "sk-ant-oat01-added-by-the-gateway";
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1";
      DISABLE_AUTOUPDATER = "1";
    };
    systemPackages = [ export import' ] ++ (with pkgs; [
      claude-code
      git ripgrep fd jq tree file patch curl wget openssl unzip p7zip xxd
      gcc gnumake pkg-config nodejs
      gdb binutils radare2 binwalk exiftool nmap socat netcat-openbsd
      (python3.withPackages (p: with p; [
        requests pwntools pycryptodome z3-solver sympy numpy pillow
      ]))
    ]);
  };
  programs.git = {
    enable = true;
    config = {
      user = {
        name = "Claude VM";
        email = "claude-vm@localhost";
      };
      init.defaultBranch = "work";
      advice.detachedHead = false;
    };
  };
}
