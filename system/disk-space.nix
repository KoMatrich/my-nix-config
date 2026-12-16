# Full-pool protection: keeps the boot path working when zroot runs full.
#
# Two reservations on zroot (docs/DISK-LAYOUT.md, "Emergency: pool full"):
#   - zroot/reserved       10G  manual safety net, never touched automatically
#   - zroot/reserved-boot   2G  released by the initrd before the blank-snapshot
#                               rollback on every boot (system/zfs.nix), so the
#                               rollback and the mounts always have headroom
#
# zfs-space-guard (this file) runs shortly after boot and every 15 minutes:
# it creates reserved-boot if it is missing, puts both reservations back, and
# reports a failed root rollback (the initrd leaves /run/rollback-failed,
# /run survives switch-root). If the pool is still too full to restore a
# reservation, it notifies and exits non-zero, and the timer keeps retrying.
#
# Test the notification path without touching the pool:
#   sudo touch /run/rollback-failed && sudo systemctl start zfs-space-guard
#
# Also mounts unsnapshotted datasets over churny dirs in the user's home
# (zroot/local/cache -> ~/.cache, zroot/local/docker -> rootless Docker's
# ~/.local/share/docker, zroot/local/vms -> ~/VMs, zroot/local/unity ->
# ~/Unity/Hub/Editor), so sanoid/syncoid stop pinning and replicating
# image layers, caches, VM disks and editor installs. A dataset created on a
# live system must be migrated by hand first, see docs/DISK-LAYOUT.md. nofail: a missing dataset only means the data
# lands in /home as before, never a failed boot.
{ config, lib, pkgs, ... }:
let
  user = config.local.user;
  # Not config.users.users.<user>.home: fileSystems feeds back into users.users
  # (via boot.supportedFilesystems), which is an infinite recursion.
  home = "/home/${user}";
  group = config.users.users.${user}.group;
  cacheMounts = {
    "${home}/.cache" = { device = "zroot/local/cache"; mode = "0700"; };
    "${home}/.local/share/docker" = { device = "zroot/local/docker"; mode = "0710"; };
    # Disposable bulk data: quickemu/test VM disks (qcow2 churn pins a whole
    # snapshot window) and Unity editor installs (re-downloadable via Hub).
    "${home}/VMs" = { device = "zroot/local/vms"; mode = "0755"; };
    "${home}/Unity/Hub/Editor" = { device = "zroot/local/unity"; mode = "0755"; };
  };

  # dataset -> refreservation; the guard only writes a value that differs.
  reservations = {
    "zroot/reserved" = "10G";
    "zroot/reserved-boot" = "2G";
  };

  guard = pkgs.writeShellApplication {
    name = "zfs-space-guard";
    runtimeInputs = [ config.boot.zfs.package pkgs.coreutils pkgs.findutils config.local.notifyDesktop ];
    text = ''
      state=/run/zfs-space-guard
      mkdir -p "$state"
      rc=0

      # One notification per condition per 6 hours.
      notify() { # <key> <urgency> <title> <body>
        stamp="$state/$1"
        if [ -n "$(find "$stamp" -mmin -360 2>/dev/null)" ]; then return 0; fi
        touch "$stamp"
        notify-desktop --urgency="$2" --app-name=ZFS --icon=drive-harddisk "$3" "$4"
      }

      ensure_reservation() { # <dataset> <size>
        ds=$1 size=$2
        if ! zfs list -H -o name "$ds" >/dev/null 2>&1; then
          echo "creating $ds with refreservation=$size"
          if ! zfs create -o canmount=off -o refreservation="$size" "$ds"; then
            echo "could not create $ds" >&2
            notify "create-''${ds//\//-}" critical "Could not create $ds" \
              "zroot is too full for its $size boot reservation. Free space, see zspace / zsnaps."
            rc=1
          fi
          return 0
        fi
        want=$(numfmt --from=iec "$size")
        have=$(zfs get -Hp -o value refreservation "$ds")
        [ "$have" = "$want" ] && return 0
        echo "restoring refreservation=$size on $ds (was $have)"
        if ! zfs set refreservation="$size" "$ds"; then
          echo "could not restore refreservation on $ds" >&2
          notify "restore-''${ds//\//-}" critical "zroot is full: $ds not restored" \
            "The $size emergency reservation could not be put back. Free space; this retries every 15 minutes."
          rc=1
        fi
      }

      ${lib.concatStrings (lib.mapAttrsToList (ds: size: ''
        ensure_reservation ${lib.escapeShellArg ds} ${lib.escapeShellArg size}
      '') reservations)}

      if [ -e /run/rollback-failed ]; then
        echo "root rollback to @blank failed in the initrd this boot" >&2
        notify rollback-failed critical "Root was not reset this boot" \
          "The initrd could not roll / back to @blank (journalctl -b -u rollback). Usually a full pool."
      fi

      exit "$rc"
    '';
  };
in
{
  environment.systemPackages = [ guard ];

  fileSystems = lib.mapAttrs (_: m: {
    inherit (m) device;
    fsType = "zfs";
    options = [
      "nofail"
      # nofail also drops the implicit ordering before local-fs.target, so
      # these would unmount while the user session still holds them ("target
      # is busy", which then keeps /home busy too). Restore the ordering only.
      "x-systemd.before=local-fs.target"
      # Otherwise Files lists the non-hidden ones (VMs, Editor) as drives.
      "x-gvfs-hide"
    ];
  }) cacheMounts;

  # A fresh dataset's root dir belongs to root; hand it to the user. tmpfiles
  # runs after local-fs.target, i.e. after these mounts. ~/.local/share must
  # exist first (home-manager creates it), or systemd creates it root-owned.
  systemd.tmpfiles.rules = lib.mapAttrsToList
    (path: m: "d ${path} ${m.mode} ${user} ${group} -") cacheMounts;

  systemd.services.zfs-space-guard = {
    description = "Restore ZFS emergency reservations, report a failed root rollback";
    after = [ "zfs.target" "local-fs.target" ];
    wants = [ "zfs.target" ];
    onFailure = [ "notify-failure@%n.service" ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = lib.getExe guard;
    };
  };

  systemd.timers.zfs-space-guard = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "1min";
      OnUnitActiveSec = "15min";
    };
  };
}
