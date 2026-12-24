# Optional sandbox for Claude Code: `claude-sandboxed` next to the normal `claude`.
#
# Built with agent-sandbox.nix (bubblewrap, flake input). Plain `claude`,
# OpenCode and T3 Code's own Claude are not touched; you pick the sandbox by
# starting this command, or by a T3 Code provider instance that points at it.
# Usage, limits and the T3 Code setup: docs/AGENT-SANDBOX.md
#
# The agent can write to the directory it was started in and to
# ~/.claude-sandbox, and nothing else of $HOME exists for it. No SSH agent, no
# /run/secrets. Its network is the public internet only: not this machine, the
# LAN, Tailscale or ZeroTier. Two parts enforce that, see "Network" below.
#
# It has its own config directory instead of ~/.claude because the hooks,
# plugins and MCP servers in ~/.claude run outside the sandbox: an agent that
# could write there could plant a hook for the next normal session.
{ config, lib, pkgs, agent-sandbox, ctf-skills, ... }:
let
  # Network, part 1: rules inside the sandbox's own network namespace.
  #
  # agent-sandbox.nix only cuts off this machine's localhost and leaves private
  # addresses open on purpose (also with `allowedDomains`). It has no option
  # for this, so the two programs it sets the namespace up with are wrapped:
  # `pasta` notes which networks this machine is attached to right now, `nft`
  # adds a table that refuses those and every non-public range. Both stop the
  # launch when something fails.
  inherit (import ./agent-networks.nix { inherit pkgs; }) nonPublicNets attachedNets;
  publicDns = "1.1.1.1";

  pastaWrapper = pkgs.writeShellScriptBin "pasta" ''
    set -euo pipefail
    AGENT_SANDBOX_HOST_NETS=$(${attachedNets})
    export AGENT_SANDBOX_HOST_NETS
    exec ${pkgs.passt}/bin/pasta "$@"
  '';

  # The host's DNS server is usually one of the refused addresses (the router
  # or Tailscale), so those lookups go to a public one instead. That also keeps
  # the names of LAN and Tailscale devices out.
  nftWrapper = pkgs.writeShellScriptBin "nft" ''
    set -euo pipefail
    : "''${AGENT_SANDBOX_HOST_NETS:?not started through the pasta wrapper}"
    {
      ${pkgs.coreutils}/bin/cat
      ${pkgs.coreutils}/bin/cat <<EOF
    table ip public_only {
      set refused {
        type ipv4_addr
        flags interval
        auto-merge
        elements = { ${lib.concatStringsSep ", " nonPublicNets}, $AGENT_SANDBOX_HOST_NETS }
      }
      chain dns {
        type nat hook output priority -101; policy accept;
        oif lo accept
        ip daddr @refused meta l4proto { tcp, udp } th dport 53 dnat to ${publicDns}
      }
      chain output {
        type filter hook output priority 10; policy accept;
        oif lo accept
        ip daddr @refused reject with icmp type admin-prohibited
      }
    }
    EOF
    } | ${pkgs.nftables}/bin/nft "$@"
  '';

  sandbox = import agent-sandbox.outPath {
    pkgs = pkgs // {
      passt = pastaWrapper;
      nftables = nftWrapper;
    };
  };
  stateDir = ".claude-sandbox";

  # Bit in the connection mark, outside the ones Tailscale uses (0xff0000).
  nixMark = "0x10000000/0x10000000";
  removeNixRules = ''
    ip46tables -D OUTPUT -m owner --gid-owner nixbld -j nix-public-only 2>/dev/null || true
    ip46tables -D INPUT -m connmark --mark ${nixMark} -j nix-not-neighbours 2>/dev/null || true
    for chain in nix-public-only nix-not-neighbours; do
      ip46tables -F "$chain" 2>/dev/null || true
      ip46tables -X "$chain" 2>/dev/null || true
    done
  '';

  claudeSandboxedUnchecked = sandbox.mkSandbox {
    pkg = pkgs.claude-code;
    binName = "claude";
    outName = "claude-sandboxed";

    allowedPackages = sandbox.commonTools ++ (with pkgs; [
      nodejs python3 gnumake
      file tree patch procps gnutar gzip xz zstd unzip
      git-lfs delta # both are referenced by the git config below
      openssl openssh netcat-openbsd # remote CTF services; no keys are exposed
    ]);

    rwDirs = [ "$HOME/${stateDir}" ];
    roFiles = [
      "$HOME/.config/git/config" # identity for commits
      "/etc/nix/nix.conf"
      "/etc/nix/registry.json" # `nixpkgs#...` means the system's nixpkgs
      "/etc/npmrc" # apps/npm-hardening.nix
    ];
    # Nix's download cache lives in the state dir; no need to scan it for
    # symlinks on every start.
    symlinkScanExcludes = [ "node_modules" ".direnv" "$HOME/${stateDir}/nix" ];

    # Projects get their toolchains from flakes, so an agent without Nix could
    # not build most of them. Builds still run in the daemon's own sandbox, and
    # the launcher refuses to start if this user is ever a trusted-user.
    allowNix = true;
    allowUnixSockets = true; # the Nix daemon is reached over one

    env = {
      CLAUDE_CONFIG_DIR = "$HOME/${stateDir}";
      # The normal Nix directories stay out: a poisoned cache or
      # trusted-settings.json there would be used by the host's nix.
      NIX_CACHE_HOME = "$HOME/${stateDir}/nix/cache";
      NIX_CONFIG_HOME = "$HOME/${stateDir}/nix/config";
      NIX_DATA_HOME = "$HOME/${stateDir}/nix/data";
      NIX_STATE_HOME = "$HOME/${stateDir}/nix/state";
      NPM_CONFIG_GLOBALCONFIG = "/etc/npmrc";
    };
  };

  # agent-sandbox updates weekly. If a new version ever finds its pasta or nft
  # another way, the rules above would silently be gone: fail the build instead.
  claudeSandboxed = pkgs.runCommand "claude-sandboxed" { } ''
    for wrapper in ${pastaWrapper} ${nftWrapper}; do
      grep -qxF "$wrapper" ${
        pkgs.closureInfo { rootPaths = [ claudeSandboxedUnchecked ]; }
      }/store-paths || {
        echo "agent-sandbox.nix no longer uses $wrapper: the LAN would be open" >&2
        exit 1
      }
    done
    mkdir -p $out/bin
    ln -s ${claudeSandboxedUnchecked}/bin/claude-sandboxed $out/bin/
  '';

  # Every ctf-skills skill pre-approves Bash for itself, so they are linked
  # into the sandbox's config only, never into ~/.claude/skills.
  ctfSkillNames = lib.attrNames (
    lib.filterAttrs (
      name: type: type == "directory" && builtins.pathExists "${ctf-skills}/${name}/SKILL.md"
    ) (builtins.readDir ctf-skills)
  );
in
{
  # Network, part 2: Nix builds. The sandbox may use the Nix daemon, which runs
  # outside it, and builds with a fixed output hash (downloads) get this
  # machine's real network. Without this, such a build reaches T3 Code and the
  # LLM proxy on localhost. It applies to every Nix build on this machine:
  # sources can only be downloaded from the internet, not from the LAN.
  # Binary caches are fetched by the daemon itself (root) and are not affected.
  networking.firewall = {
    extraCommands = removeNixRules + ''
      ip46tables -N nix-public-only
      ip46tables -A nix-public-only -j CONNMARK --set-xmark ${nixMark}
      ip46tables -A nix-public-only -p udp --dport 53 -j RETURN
      ip46tables -A nix-public-only -p tcp --dport 53 -j RETURN
      ip46tables -A nix-public-only -m addrtype --dst-type LOCAL -j REJECT
      iptables -w -A nix-public-only -d ${lib.concatStringsSep "," nonPublicNets} -j REJECT
      ip6tables -w -A nix-public-only -d ::1/128,fc00::/7,fe80::/10,ff00::/8 -j REJECT
      ip46tables -I OUTPUT -m owner --gid-owner nixbld -j nix-public-only

      # Neighbours with a public address, such as the router's own: their
      # replies arrive with an unreduced hop count, unlike anything that came
      # through a router. Only on real network cards, because a Tailscale exit
      # node may answer like a neighbour.
      ip46tables -N nix-not-neighbours
      ip46tables -A nix-not-neighbours -p udp --sport 53 -j RETURN
      ip46tables -A nix-not-neighbours -p tcp --sport 53 -j RETURN
      for card in wl+ en+ eth+ usb+; do
        for hops in 64 128 255; do
          iptables -w -A nix-not-neighbours -i "$card" -m ttl --ttl-eq "$hops" -j DROP
          ip6tables -w -A nix-not-neighbours -i "$card" -m hl --hl-eq "$hops" -j DROP
        done
      done
      ip46tables -I INPUT -m connmark --mark ${nixMark} -j nix-not-neighbours
    '';
    extraStopCommands = removeNixRules;
  };

  home-manager.users.${config.local.user} = {
    home.packages = [ claudeSandboxed ];

    home.file = {
      "${stateDir}/CLAUDE.md".text = ''
        # You are running in a sandbox

        - Only the current project and `~/${stateDir}` are writable. The rest of the home
          directory and the SSH agent do not exist here.
        - The network is the public internet only. This machine, the LAN, Tailscale and
          ZeroTier are refused on purpose, also from Nix builds: do not look for a way around it.
        - There are no git credentials: commit, but leave pushing to the user.
        - There is no apt, brew or sudo, and pip cannot install system-wide. Get tools from
          Nix: `nix shell nixpkgs#radare2 nixpkgs#binwalk -c r2 -v`, or for Python libraries
          `nix shell --impure --expr 'with import (builtins.getFlake "nixpkgs") {}; python3.withPackages (p: [ p.pwntools p.z3-solver ])'`.
          Where a skill says `apt install X` or `pip install X`, do this instead, and never
          run `install_ctf_tools.sh`.
        - Only use `nix develop` or `nix build` in a directory that is a git repo with its
          build output in `.gitignore`; otherwise Nix copies the whole directory into the store.
      '';
    }
    // lib.listToAttrs (
      map (name: {
        name = "${stateDir}/skills/${name}";
        value.source = "${ctf-skills}/${name}";
      }) ctfSkillNames
    );
  };
}
