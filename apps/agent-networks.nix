# Not a module: which networks a sandboxed agent must never reach. Used by
# agent-sandbox.nix (claude-sandboxed) and agent-vm.nix (claude-vm).
{ pkgs }:
{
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
}
