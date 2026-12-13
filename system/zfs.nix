# ZFS core: boot-time root rollback ("erase your darlings"), pool imports,
# encryption unlock, scrub/trim maintenance, ARC sizing.
# See docs/DISK-LAYOUT.md for what is wiped vs persisted.
{ config, lib, pkgs, ... }:
{
  boot.supportedFilesystems = [ "zfs" ];

  # hostId is required by ZFS and baked into the pools; do not change it
  # after install or the pools will refuse to import without -f.
  # (Set in configuration.nix: networking.hostId)

  # zroot prompts for its passphrase in initrd. zstorage is listed too so the
  # stage-2 import service loads its key from the keyfile on /persist
  # (keylocation=file:///persist/zfs/zstorage.key, set in INSTALL.md step 6);
  # only the exact names listed here get load-key, so the raw-received
  # zstorage/backup/* datasets stay locked as intended.
  boot.zfs.requestEncryptionCredentials = [ "zroot" "zstorage" ];
  boot.zfs.forceImportRoot = false;

  # zstorage is imported in stage 2. Its key lives on /persist (neededForBoot,
  # so already mounted), meaning one passphrase at boot unlocks everything.
  boot.zfs.extraPools = [ "zstorage" ];

  # Modern systemd-based initrd. The rollback service resets / to the blank
  # snapshot on every boot, after the pool is imported and unlocked but before
  # the root filesystem is mounted.
  boot.initrd.systemd.enable = true;
  #
  # Before rolling back it drops the 2G zroot/reserved-boot reservation, so a
  # pool that filled up during the last session still has room for the
  # rollback and the mounts; zfs-space-guard (system/disk-space.nix) puts it
  # back after boot. The unit is only wanted, not required: if the rollback
  # fails the boot continues with the old /, and /run/rollback-failed (/run
  # survives switch-root) makes the guard tell you.
  boot.initrd.systemd.services.rollback = {
    description = "Rollback root filesystem to blank snapshot";
    wantedBy = [ "initrd.target" ];
    after = [ "zfs-import-zroot.service" ];
    before = [ "sysroot.mount" ];
    unitConfig.DefaultDependencies = "no";
    serviceConfig.Type = "oneshot";
    # A stuck rollback must not hang the boot forever.
    serviceConfig.TimeoutSec = "2min";
    script = ''
      zfs=${config.boot.zfs.package}/sbin/zfs
      $zfs set refreservation=none zroot/reserved-boot \
        || echo "could not release zroot/reserved-boot, continuing"
      if ! $zfs rollback -r zroot/local/root@blank; then
        touch /run/rollback-failed
        exit 1
      fi
    '';
  };

  # Any stage-1 failure (pool import, a mount) lands in a root shell with
  # zfs/zpool instead of "the root account is locked". Passwordless on
  # purpose: the real root hash lives on /persist, which the initrd cannot
  # read, and hashes are kept out of git. This adds nothing for someone at
  # the keyboard - the ESP and initrd are unencrypted and the systemd-boot
  # editor can already change the kernel command line - and the pool key is
  # never in the initrd. Get the shell on purpose: hold Space at power-on,
  # `e` on the entry, append rd.systemd.unit=emergency.target.
  # What to do in it: docs/RECOVERY.md, "Pool is 100% full".
  boot.initrd.systemd.emergencyAccess = true;

  # NumLock on for the zroot passphrase prompt. The prompt is a plain
  # systemd-ask-password query on /dev/tty1, so flipping the VT's default LED
  # state before the password agent runs is enough. extraBin copies setleds
  # and its closure into the initrd.
  boot.initrd.systemd.extraBin.setleds = "${pkgs.kbd}/bin/setleds";
  boot.initrd.systemd.services.numlock = {
    description = "Enable NumLock on the console";
    wantedBy = [ "initrd.target" ];
    before = [ "systemd-ask-password-console.service" "initrd.target" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      StandardInput = "tty";
      TTYPath = "/dev/tty1";
      ExecStart = "/bin/setleds -D +num";
    };
  };

  # console.keyMap only reaches the initrd via systemd-vconsole-setup, which
  # is triggered async by udev on vtcon events and races the passphrase
  # prompt: journalctl -b -1 shows it logging "Configuration of first virtual
  # console was skipped, ignoring remaining ones" at 1.4s, then the password
  # query already starting on tty1 at 2.2s with the keymap never applied.
  # Load it directly instead, same fix shape as numlock above.
  boot.initrd.systemd.extraBin.loadkeys = "${pkgs.kbd}/bin/loadkeys";
  boot.initrd.systemd.services.keymap = {
    description = "Load console keymap for the zroot passphrase prompt";
    wantedBy = [ "initrd.target" ];
    before = [ "systemd-ask-password-console.service" "initrd.target" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      StandardInput = "tty";
      TTYPath = "/dev/tty1";
      ExecStart = "/bin/loadkeys ${config.console.keyMap}";
    };
  };

  # A dead/absent SSD must not block boot; only /games, Ollama models and
  # backups live there.
  fileSystems."/games".options = [ "nofail" ];
  fileSystems."/var/lib/ollama-models".options = [ "nofail" ];

  # Monthly integrity check of all data on both pools.
  services.zfs.autoScrub = {
    enable = true;
    interval = "monthly";
  };
  services.zfs.trim.enable = true;

  # Cap the ZFS ARC at 12 GiB so games and dev tools keep most of the 32 GiB.
  # ARC shrinks under memory pressure, but slowly - a hard cap behaves better
  # on a desktop. Tune here if needed.
  boot.kernelParams = [ "zfs.zfs_arc_max=12884901888" ];
}
