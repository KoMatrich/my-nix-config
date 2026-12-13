# Redundancy: sanoid snapshots zroot/safe/* every 15 minutes, syncoid
# replicates them to the second disk (zstorage/backup/*) shortly after.
# If the NVMe dies, at most ~15 minutes of work is lost.
# Games (/games) and /nix are intentionally NOT replicated - re-downloadable
# and rebuildable respectively. See docs/RECOVERY.md for restore procedures.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  # source dataset -> replica dataset (same pairs as services.syncoid below)
  pruneTargets = {
    "zroot/safe/home" = "zstorage/backup/home";
    "zroot/safe/persist" = "zstorage/backup/persist";
  };

  snapshotAgePrune = pkgs.writeShellApplication {
    name = "snapshot-age-prune";
    runtimeInputs = [
      config.boot.zfs.package
      pkgs.coreutils
      pkgs.gnused
    ];
    text = ''
      now=$(date +%s)
      cut_day=$((now - 86400))
      cut_week=$((now - 7 * 86400))

      prune() { # <source dataset> <replica dataset>
        src=$1 dst=$2

        # Short names (after @) of what the replica has; empty if it is absent.
        declare -A on_replica=()
        while read -r s; do on_replica["$s"]=1; done < <(
          zfs list -H -t snapshot -d 1 -o name "$dst" 2>/dev/null | sed 's/.*@//' || true)

        # Oldest first, so the first snapshot seen for a day is its earliest.
        mapfile -t rows < <(zfs list -H -p -t snapshot -d 1 -o name,creation -s creation "$src")

        # Newest snapshot present on both sides: the syncoid incremental base.
        base=""
        for row in "''${rows[@]}"; do
          s=''${row%%$'\t'*}; s=''${s#*@}
          if [ -n "''${on_replica[$s]:-}" ]; then base=$s; fi
        done

        # Pass 1: which snapshot represents each calendar day (1-7 days old).
        declare -A keep=()
        for row in "''${rows[@]}"; do
          name=''${row%%$'\t'*}; ts=''${row##*$'\t'}; s=''${name#*@}
          case $s in autosnap_*) ;; *) continue ;; esac
          [ "$ts" -lt "$cut_day" ] && [ "$ts" -ge "$cut_week" ] || continue
          day=$(date -d "@$ts" +%F)
          case $s in
            *_daily) keep["$day"]=$s ;;
            *) [ -n "''${keep[$day]:-}" ] || keep["$day"]=$s ;;
          esac
        done

        # Pass 2: destroy everything outside the policy.
        for row in "''${rows[@]}"; do
          name=''${row%%$'\t'*}; ts=''${row##*$'\t'}; s=''${name#*@}
          case $s in autosnap_*) ;; *) continue ;; esac
          [ "$ts" -lt "$cut_day" ] || continue
          [ "$s" != "$base" ] || continue
          if [ "$ts" -ge "$cut_week" ]; then
            day=$(date -d "@$ts" +%F)
            [ "''${keep[$day]:-}" != "$s" ] || continue
          fi
          if [ -n "''${DRY_RUN:-}" ]; then
            echo "would destroy $name"
          else
            # A held snapshot fails here and is retried on the next run.
            zfs destroy "$name" || echo "could not destroy $name" >&2
          fi
        done
      }

      ${lib.concatStrings (
        lib.mapAttrsToList (src: dst: ''
          prune ${lib.escapeShellArg src} ${lib.escapeShellArg dst}
        '') pruneTargets
      )}
    '';
  };
in
{
  services.sanoid = {
    enable = true;
    # Default sanoid cadence is hourly; run every 15 min for the frequent snaps.
    interval = "*:0/15";
    templates = {
      # Source datasets on the fast NVMe pool.
      source = {
        frequently = 16; # 16 x 15min = 4 hours of fine-grained history
        frequent_period = 15;
        # Kept short on the NVMe: a deleted big file stays pinned by
        # snapshots for at most a week. The SSD replica keeps the long
        # history (backup template below), so nothing is lost.
        hourly = 24;
        daily = 7;
        monthly = 0;
        autosnap = true;
        autoprune = true;
      };
      # Replicated copies on the SSD: no snapshots taken here (they arrive via
      # syncoid), only pruning, with longer retention.
      backup = {
        frequently = 0;
        hourly = 72;
        daily = 30;
        monthly = 3;
        autosnap = false;
        autoprune = true;
      };
    };
    datasets = {
      "zroot/safe/home".useTemplate = [ "source" ];
      "zroot/safe/persist".useTemplate = [ "source" ];
      # These datasets are created by syncoid's first run; sanoid logs a
      # harmless warning until then.
      "zstorage/backup/home".useTemplate = [ "backup" ];
      "zstorage/backup/persist".useTemplate = [ "backup" ];
    };
  };

  services.syncoid = {
    enable = true;
    # Offset 5 min after each sanoid tick so fresh snapshots get replicated.
    interval = "*:5/15";
    # Replicate only sanoid's snapshots instead of creating extra sync snaps.
    commonArgs = [ "--no-sync-snap" ];
    commands = {
      "zroot/safe/home" = {
        target = "zstorage/backup/home";
        sendOptions = "w"; # raw send: backups stay encrypted, keys never loaded
        recvOptions = "u"; # never mount received datasets
      };
      "zroot/safe/persist" = {
        target = "zstorage/backup/persist";
        sendOptions = "w";
        recvOptions = "u";
      };
    };
    # The module runs syncoid as an unprivileged user with delegated ZFS
    # permissions. If raw receives ever fail with a permission error, the
    # simple fallback is:
    #   services.syncoid.user = "root";
  };

  # sanoid's retention counts snapshots, not time. The laptop is often off, so
  # "daily = 7" really meant "the last 7 daily snapshots, however old" and a
  # deleted file stayed pinned for 8+ days (the full-pool incident of
  # 2026-12-12). This job enforces the intended AGE policy on the NVMe:
  #   - anything younger than 24 h stays (frequent + hourly snapshots)
  #   - between 1 and 7 days old: exactly one snapshot per calendar day
  #     (the _daily one, else the earliest of that day, so a day the laptop
  #     missed midnight still keeps something)
  #   - older than 7 days goes
  # The newest snapshot that also exists on the replica is never destroyed,
  # even when it is older (syncoid is skipped on battery), because it is the
  # incremental base. Only autosnap_* snapshots are touched; the replica keeps
  # its own, longer history (backup template above).
  # Preview without destroying: sudo DRY_RUN=1 snapshot-age-prune
  environment.systemPackages = [ snapshotAgePrune ];

  systemd.timers.snapshot-age-prune = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "hourly";
      Persistent = true;
    };
  };

  # A failed snapshot or replication run pops up a desktop notification
  # (system/notify.nix) instead of only landing in the journal. Unit names
  # follow the syncoid module: "zroot/safe/home" -> syncoid-zroot-safe-home.
  systemd.services =
    let
      escapeUnitName =
        name:
        lib.concatMapStrings (s: if lib.isList s then "-" else s) (
          builtins.split "[^a-zA-Z0-9_.\\-]+" name
        );
      alert = {
        onFailure = [ "notify-failure@%n.service" ];
      };
    in
    {
      sanoid = alert;
      zfs-scrub = alert;
      snapshot-age-prune = alert // {
        description = "Enforce age-based snapshot retention on zroot/safe/*";
        after = [
          "zfs.target"
          "sanoid.service"
        ];
        serviceConfig = {
          Type = "oneshot";
          ExecStart = lib.getExe snapshotAgePrune;
        };
      };
    }
    // lib.mapAttrs' (
      name: _:
      lib.nameValuePair "syncoid-${escapeUnitName name}" (
        alert
        // {
          # Skip replication on battery: each run wakes the zstorage SATA SSD
          # and does ZFS send/receive work every 15 minutes. sanoid keeps taking
          # snapshots on zroot, and the first run back on AC sends everything
          # that piled up, so nothing is lost; the replica is just stale while
          # unplugged. A skipped run is not a failure, so no alert fires.
          unitConfig.ConditionACPower = true;
        }
      )
    ) config.services.syncoid.commands;
}
