# Docs
# ====
# docs/INSTALL.md     - full (re)install runbook (disko, ZFS, blank snapshot)
# docs/DISK-LAYOUT.md - pools, datasets, what is wiped/persisted/replicated
# docs/RECOVERY.md    - disk failure & file restore procedures
# docs/CHEATSHEET.md  - daily commands and aliases (rebuild, update, fsdiff, ...)

{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    
    disko.url = "github:nix-community/disko";
    disko.inputs.nixpkgs.follows = "nixpkgs";
    
    home-manager.url = "github:nix-community/home-manager/release-26.11";
    home-manager.inputs.nixpkgs.follows = "nixpkgs";
    
    # impermanence's own nixpkgs/home-manager inputs are only used by its
    # tests; follow ours so the lock does not carry two more nixpkgs copies.
    impermanence.url = "github:nix-community/impermanence";
    impermanence.inputs.nixpkgs.follows = "nixpkgs";
    impermanence.inputs.home-manager.follows = "home-manager";

    # Tracks upstream releases faster than nixpkgs. Deliberately NOT following
    # our nixpkgs: its overlay builds against our package set anyway, and the
    # unfollowed lock entry is only what upstream tests/caches against.
    claude-code-nix.url = "github:sadjow/claude-code-nix";

    # llm-toolkit: queueing e-INFRA proxy + on-demand OCR daemon (our own repo,
    # https://github.com/KoMatrich/llm-toolkit). Overlay (pkgs.llm-toolkit) and
    # Home Manager module (services.llm-toolkit, used in home.nix) are wired in
    # `outputs` below. Following our nixpkgs is safe: it builds from source
    # against whatever package set it is given. Pick up new commits with
    # `nix flake update llm-toolkit`; `update` and the weekly auto-update do too.
    llm-toolkit.url = "github:KoMatrich/llm-toolkit";
    llm-toolkit.inputs.nixpkgs.follows = "nixpkgs";

    # T3 Code (t3.codes) -- our fork of clementpoiret/t3code-flake, which wraps
    # the official release AppImage and bumps itself daily. Applied as an
    # overlay below and installed as pkgs.t3code-desktop in home.nix. Following
    # our nixpkgs is safe: the overlay builds against the system package set.
    # Pick up a new T3 Code release with `nix flake update t3code`.
    t3code.url = "github:KoMatrich/t3code-flake";
    t3code.inputs.nixpkgs.follows = "nixpkgs";

    # sops-nix: decrypts secrets/*.yaml (age, see .sops.yaml) into /run/secrets
    # at activation. Used for MCP server tokens, see apps/mcp.nix.
    sops-nix.url = "github:Mic92/sops-nix";
    sops-nix.inputs.nixpkgs.follows = "nixpkgs";

    # agent-sandbox.nix: bubblewrap wrapper behind the optional
    # `claude-sandboxed` command, see apps/agent-sandbox.nix.
    agent-sandbox.url = "github:archie-judd/agent-sandbox.nix";
    agent-sandbox.inputs.nixpkgs.follows = "nixpkgs";

    # ctf-skills: CTF instructions for the sandboxed Claude. Pinned to a commit
    # on purpose, so the weekly auto-update cannot bring in unread instructions
    # for an agent. To update: read the diff on GitHub, then change the hash.
    ctf-skills.url = "github:ljagiello/ctf-skills/4d8e6e7807b56c1f2e2735afcff495e7aae7c9ab";
    ctf-skills.flake = false;
  };

  outputs = {
    nixpkgs,
    home-manager,
    impermanence,
    disko,
    claude-code-nix,
    t3code,
    llm-toolkit,
    sops-nix,
    agent-sandbox,
    ctf-skills,
    ...
    }:
    let
      system = "x86_64-linux";
    in
    {
      # Named after networking.hostName so `nh os switch` / `nixos-rebuild
      # --flake /etc/nixos` resolve it automatically.
      nixosConfigurations."BLACK-BOX" = nixpkgs.lib.nixosSystem {
        # Only for apps/agent-sandbox.nix.
        specialArgs = { inherit agent-sandbox ctf-skills; };
        modules = [
          {
            nixpkgs.overlays = [
              claude-code-nix.overlays.default
              t3code.overlays.default
              llm-toolkit.overlays.default
              # Claude Desktop (Anthropic's Linux beta, only shipped as a .deb),
              # repackaged in-repo; update procedure in its package.nix.
              (final: _prev: { claude-desktop = final.callPackage ./pkgs/claude-desktop/package.nix { }; })
            ];
          }
          { home-manager.sharedModules = [ llm-toolkit.homeManagerModules.default ]; }
          disko.nixosModules.disko
          home-manager.nixosModules.home-manager
          impermanence.nixosModules.impermanence
          sops-nix.nixosModules.sops
          ./configuration.nix
        ];
      };

      # `nix fmt <file>` (RFC 166 style). Not run over the whole repo yet, to
      # keep history readable; format files as you touch them.
      formatter.${system} = nixpkgs.legacyPackages.${system}.nixfmt;
    };
}

