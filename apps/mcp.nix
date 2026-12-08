# MCP servers for the coding agents, declared once here and handed to each
# client directly (no proxy/gateway in between). See docs/MCP.md.
#
# - Claude Code: written into the user scope of ~/.claude.json at activation,
#   so every `claude` sees them, including the one T3 Code bundles.
# - OpenCode: ~/.config/opencode/mcp.json, loaded through OPENCODE_CONFIG by
#   the opencode wrapper in home.nix and merged over the hand-kept opencode.json.
#
# Tokens live in secrets/mcp.yaml (sops, age), decrypted by sops-nix into
# /run/secrets/mcp/* readable only by the user. They never enter the Nix store,
# a client config or a process's argv: remote servers read the Authorization
# header from the file at connect time, local ones get it in their environment.
{ config, lib, pkgs, ... }:

let
  user = config.local.user;
  secret = name: config.sops.secrets."mcp/${name}".path;

  # Remote (streamable HTTP) servers. `auth` is the sops key holding the whole
  # Authorization header value, "Bearer <token>".
  remote = {
    coldmailer = {
      url = "https://coldmailer.scg.cz/mcp";
      auth = "coldmailer_authorization";
    };
    coolify-rw = {
      url = "https://coolify.destiler.io/mcp";
      auth = "coolify_authorization";
    };
  };

  # Local (stdio) servers: a launcher that loads its token from /run/secrets.
  local = {
    # NixOS/Home Manager/nix-darwin option and package search plus version
    # history (mcp-nixos). Needs no token. It queries the public search index,
    # not this flake: confirm names against the pinned nixpkgs with
    # `nix eval .#nixosConfigurations.BLACK-BOX.options.<path>`.
    nixos = lib.getExe pkgs.mcp-nixos;

    grafana = pkgs.writeShellScript "mcp-grafana" ''
      export GRAFANA_URL=https://ctf-logs.crested-porgy.ts.net
      GRAFANA_SERVICE_ACCOUNT_TOKEN=$(< ${secret "grafana_api_key"})
      export GRAFANA_SERVICE_ACCOUNT_TOKEN
      exec ${pkgs.mcp-grafana}/bin/mcp-grafana -t stdio "$@"
    '';
  };

  secretNames = [ "grafana_api_key" ] ++ lib.mapAttrsToList (_: s: s.auth) remote;

  # Claude Code runs headersHelper on every connect and sends the JSON object
  # it prints as extra headers.
  headersHelper = name: auth: pkgs.writeShellScript "mcp-${name}-headers" ''
    exec ${lib.getExe pkgs.jq} -cn --rawfile v ${secret auth} '{Authorization: ($v | rtrimstr("\n"))}'
  '';

  claudeServers =
    lib.mapAttrs (name: s: {
      type = "http";
      inherit (s) url;
      headersHelper = "${headersHelper name s.auth}";
    }) remote
    // lib.mapAttrs (_: launcher: {
      type = "stdio";
      command = "${launcher}";
      args = [ ];
      env = { };
    }) local;

  opencodeConfig = {
    "$schema" = "https://opencode.ai/config.json";
    mcp =
      lib.mapAttrs (_: s: {
        type = "remote";
        inherit (s) url;
        headers.Authorization = "{file:${secret s.auth}}";
      }) remote
      // lib.mapAttrs (_: launcher: {
        type = "local";
        command = [ "${launcher}" ];
      }) local;
  };

  claudeServersJson = pkgs.writeText "claude-mcp-servers.json" (builtins.toJSON claudeServers);

  # Upserts our servers into ~/.claude.json's user scope and drops the ones a
  # previous generation added but this one no longer declares. Servers added by
  # hand (`claude mcp add -s user`) are left alone. Writes only on a change.
  syncClaude = pkgs.writeShellScript "sync-claude-mcp" ''
    set -eu
    jq=${lib.getExe pkgs.jq}
    cfg="$HOME/.claude.json"
    state="''${XDG_STATE_HOME:-$HOME/.local/state}/nix-mcp/claude-servers.json"
    [ -f "$cfg" ] || echo '{}' > "$cfg"
    prev='[]'
    [ -f "$state" ] && prev=$(cat "$state")
    tmp=$(mktemp "$cfg.XXXXXX")
    $jq --slurpfile want ${claudeServersJson} --argjson prev "$prev" '
      .mcpServers = ((.mcpServers // {})
        | with_entries(select(.key as $k | ($prev | index($k)) == null)))
        + $want[0]
    ' "$cfg" > "$tmp"
    if [ "$($jq -cS .mcpServers "$tmp")" = "$($jq -cS '.mcpServers // {}' "$cfg")" ]; then
      rm -f "$tmp"
    else
      chmod 600 "$tmp"
      mv "$tmp" "$cfg"
      echo "Updated MCP servers in $cfg"
    fi
    mkdir -p "$(dirname "$state")"
    $jq -c 'keys' ${claudeServersJson} > "$state"
  '';
in
{
  sops = {
    defaultSopsFile = ../secrets/mcp.yaml;
    # The persisted copy: /etc/ssh is only bind-mounted from /persist
    # (apps/impermanence.nix) and may not be there yet when secrets decrypt.
    age.sshKeyPaths = [ "/persist/etc/ssh/ssh_host_ed25519_key" ];
    gnupg.sshKeyPaths = [ ];
    secrets = lib.genAttrs (map (n: "mcp/${n}") secretNames) (_: {
      owner = user;
      mode = "0400";
    });
  };

  home-manager.users.${user} = { lib, ... }: {
    # sops/age to edit secrets/*.yaml (user key: ~/.config/sops/age/keys.txt),
    # ssh-to-age to add a recipient from an SSH key.
    home.packages = [ pkgs.sops pkgs.age pkgs.ssh-to-age ];

    xdg.configFile."opencode/mcp.json".text = builtins.toJSON opencodeConfig;

    home.activation.claudeMcpServers = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
      run ${syncClaude}
    '';
  };
}
