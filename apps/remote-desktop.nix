# Remote desktop: Sunshine (host, here) + Moonlight (client, on the phone or
# another computer). Usage and pairing: docs/REMOTE-DESKTOP.md.
#
# Reachable over Tailscale only; the ports are in system/firewall.nix.
{ lib, pkgs, ... }:
let
  # What Sunshine cannot do itself on an unattended machine:
  #
  #   1. Wake a blanked screen. KMS capture needs a lit panel, and Sunshine
  #      checks that *before* it runs an app's prep-cmd, so a prep-cmd is too
  #      late. Moonlight talks to 47984/47989 as soon as it is opened, so a
  #      connection there is the signal to turn the panel on. The session
  #      stays locked: the password is typed through Moonlight.
  #   2. Keep the screen on and the machine awake while someone is only
  #      watching. Sunshine's video socket (UDP 47998) exists exactly as long
  #      as a stream does.
  remoteDesktopWake = pkgs.writeShellApplication {
    name = "remote-desktop-wake";
    runtimeInputs = [ pkgs.glib pkgs.gnused pkgs.iproute2 pkgs.gnome-session pkgs.procps pkgs.coreutils ];
    text = ''
      dc=(--session --dest org.gnome.Mutter.DisplayConfig --object-path /org/gnome/Mutter/DisplayConfig)
      inhibit_pid=""

      wake() {
        local mode
        mode=$(gdbus call "''${dc[@]}" --method org.freedesktop.DBus.Properties.Get \
          org.gnome.Mutter.DisplayConfig PowerSaveMode \
          | sed -nE 's/^\(<(int32 )?(-?[0-9]+)>,\)$/\2/p') || return 0
        # 0 = on, -1 = unsupported
        case "$mode" in ""|0|-1) return 0 ;; esac
        echo "client connected, turning the screen on"
        gdbus call "''${dc[@]}" --method org.freedesktop.DBus.Properties.Set \
          org.gnome.Mutter.DisplayConfig PowerSaveMode "<int32 0>" >/dev/null || true
      }

      while sleep 2; do
        clients=$(ss -Htn state established state time-wait \
          '( sport = :47984 or sport = :47989 )')
        streaming=$(ss -Hlun 'sport = :47998')

        if [ -n "$clients$streaming" ]; then wake; fi

        if [ -n "$streaming" ] && [ -z "$inhibit_pid" ]; then
          echo "stream started, blocking idle and suspend"
          gnome-session-inhibit --app-id sunshine --reason "Remote desktop session" \
            --inhibit idle:suspend sleep infinity &
          inhibit_pid=$!
        elif [ -z "$streaming" ] && [ -n "$inhibit_pid" ]; then
          echo "stream ended"
          # The inhibitor lives in the parent; its `sleep` child would linger.
          pkill -P "$inhibit_pid" || true
          kill "$inhibit_pid" 2>/dev/null || true
          wait "$inhibit_pid" 2>/dev/null || true
          inhibit_pid=""
        fi
      done
    '';
  };
in
{
  services.sunshine = {
    enable = true;
    # DRM/KMS capture. The portal alternative asks for consent on the PC's own
    # screen, which is no use when nobody is sitting there.
    capSysAdmin = true;
    openFirewall = false;

    settings = {
      capture = "kms";
      # The panel is wired to the Intel GPU, so encode there: no copy between
      # GPUs, and the NVIDIA card can stay powered down.
      encoder = "vaapi";
      # by-path: renderD128/129 can swap between boots.
      adapter_name = "/dev/dri/by-path/pci-0000:00:02.0-render";
      # Web UI (settings, pairing PIN) from this machine only.
      origin_web_ui_allowed = "pc";
      upnp = "disabled";
    };

    applications.apps = [{
      name = "Desktop";
      image-path = "desktop.png";
    }];
  };

  systemd.user.services.remote-desktop-wake = {
    description = "Turn the screen on for remote desktop clients and keep it on";
    wantedBy = [ "graphical-session.target" ];
    partOf = [ "graphical-session.target" ];
    after = [ "graphical-session.target" ];
    serviceConfig = {
      ExecStart = lib.getExe remoteDesktopWake;
      Restart = "on-failure";
      RestartSec = 10;
    };
  };
}
