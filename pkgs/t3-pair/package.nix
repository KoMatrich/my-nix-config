# Pairing helper for the T3 Code server (home.nix).
#   t3-pair           QR code for the phone, over Tailscale
#   t3-pair desktop   link for the desktop app on this machine
#   t3-pair check     notify when a pairing has expired or is about to
{ writeShellApplication, t3code, coreutils, jq, kitty, libnotify, qrencode
, sqlite, systemd, tailscale, wl-clipboard, warnDays ? 7 }:

writeShellApplication {
  name = "t3-pair";
  runtimeInputs = [
    t3code coreutils jq kitty libnotify qrencode sqlite systemd tailscale
    wl-clipboard
  ];
  text = ''
    port=3773

    # A one-use pairing link; the session it creates lasts much longer.
    pair_url() {
      t3 auth pairing create --base-url "$1" --label "$2" --ttl 10m --json | jq -er .pairUrl
    }

    # $1: client device types (SQL list), $2: t3-pair subcommand, $3: name
    warn() {
      # Seconds left on the newest pairing of this kind; empty if never paired.
      # Read from the database: `t3 auth session list` hides expired ones.
      left=$(sqlite3 -readonly "$HOME/.t3/userdata/statev2.sqlite" \
        "select cast((julianday(max(expires_at)) - julianday('now')) * 86400 as int)
         from auth_sessions
         where subject = 'one-time-token' and method = 'bearer-access-token'
           and revoked_at is null and client_device_type in ($1);")
      [ -n "$left" ] || return 0
      [ "$left" -le $((${toString warnDays} * 86400)) ] || return 0
      if [ "$left" -le 0 ]; then
        title="T3 Code: $3 pairing has expired"
      else
        title="T3 Code: $3 pairing expires in $(((left + 86399) / 86400)) day(s)"
      fi
      action=$(notify-send --app-name="T3 Code" --icon=t3code --urgency=critical \
        --action=pair="Pair again" "$title" "Or run: t3-pair $2") || return 0
      [ "$action" = pair ] || return 0
      # Its own unit, so the window outlives this check.
      systemd-run --user --collect --quiet kitty \
        -o remember_window_size=no -o initial_window_width=90c \
        -o initial_window_height=40c --hold "$0" "$2"
    }

    case "''${1:-phone}" in
      phone)
        ip=$(tailscale ip -4 | head -n1)
        url=$(pair_url "http://$ip:$port" phone)
        qrencode -t ansiutf8 -m 2 "$url"
        printf '\nScan in the T3 Code app with Tailscale on. One use, valid 10 minutes.\n%s\n' "$url"
        ;;
      desktop)
        url=$(pair_url "http://127.0.0.1:$port" desktop-gui)
        wl-copy "$url" >/dev/null 2>&1 || true
        printf 'In T3 Code add an environment and paste this link (copied to the clipboard).\nOne use, valid 10 minutes.\n%s\n' "$url"
        ;;
      check)
        warn "'mobile', 'tablet'" phone phone &
        warn "'desktop'" desktop desktop &
        wait
        ;;
      *)
        echo "usage: t3-pair [phone|desktop|check]" >&2
        exit 2
        ;;
    esac
  '';
}
