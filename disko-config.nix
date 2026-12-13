# Disk layout: two ZFS pools, "erase your darlings" style.
# See docs/DISK-LAYOUT.md for the full picture and docs/INSTALL.md for the runbook.
#
#   nvme0n1 (256G, fast)  -> ESP (/boot) + pool `zroot`
#   sda     (512G, slow)  -> pool `zstorage`
#
# Both pools use ZFS native encryption with the SAME passphrase:
#   - zroot asks for it at boot (keylocation=prompt)
#   - zstorage reads it from a keyfile that lives on zroot (/persist/zfs/zstorage.key)
#     At format time disko needs a non-interactive key, so the keyfile is staged at
#     /tmp/zstorage.key; INSTALL.md moves it into /persist and updates keylocation.
{
  disko.devices = {
    disk = {
      main = {
        type = "disk";
        device = "/dev/nvme0n1";
        content = {
          type = "gpt";
          partitions = {
            ESP = {
              size = "1G";
              type = "EF00";
              content = {
                type = "filesystem";
                format = "vfat";
                mountpoint = "/boot";
                mountOptions = [ "umask=0077" ];
              };
            };
            zfs = {
              size = "100%";
              content = {
                type = "zfs";
                pool = "zroot";
              };
            };
          };
        };
      };

      data = {
        type = "disk";
        device = "/dev/sda";
        content = {
          type = "gpt";
          partitions = {
            zfs = {
              size = "100%";
              content = {
                type = "zfs";
                pool = "zstorage";
              };
            };
          };
        };
      };
    };

    zpool = {
      zroot = {
        type = "zpool";
        options = {
          ashift = "12";
          autotrim = "on";
        };
        rootFsOptions = {
          compression = "zstd";
          atime = "off";
          xattr = "sa";
          acltype = "posixacl";
          dnodesize = "auto";
          normalization = "formD";
          mountpoint = "none";
          canmount = "off";
          "com.sun:auto-snapshot" = "false";
          encryption = "aes-256-gcm";
          keyformat = "passphrase";
          keylocation = "prompt";
        };
        datasets = {
          # local/* = disposable or rebuildable, never replicated
          "local" = {
            type = "zfs_fs";
            options.canmount = "off";
          };
          "local/root" = {
            type = "zfs_fs";
            mountpoint = "/";
            options.mountpoint = "legacy";
            # The blank snapshot the initrd rolls back to on every boot.
            postCreateHook = "zfs list -t snapshot zroot/local/root@blank || zfs snapshot zroot/local/root@blank";
          };
          "local/nix" = {
            type = "zfs_fs";
            mountpoint = "/nix";
            options.mountpoint = "legacy";
          };
          # Churny, rebuildable user data kept OUT of safe/home so the 15-min
          # snapshots and the replica do not pin it: ~/.cache and the rootless
          # Docker data root. Mounted by system/disk-space.nix (not here: the
          # paths contain the user name, and this file is also run standalone
          # by disko at install time).
          "local/cache" = {
            type = "zfs_fs";
            options.mountpoint = "legacy";
          };
          "local/docker" = {
            type = "zfs_fs";
            options.mountpoint = "legacy";
          };
          # ~/VMs (quickemu disks) and ~/Unity/Hub/Editor (editor installs).
          "local/vms" = {
            type = "zfs_fs";
            options.mountpoint = "legacy";
          };
          "local/unity" = {
            type = "zfs_fs";
            options.mountpoint = "legacy";
          };
          # safe/* = the data that matters; snapshotted + replicated to zstorage
          "safe" = {
            type = "zfs_fs";
            options.canmount = "off";
          };
          "safe/home" = {
            type = "zfs_fs";
            mountpoint = "/home";
            options.mountpoint = "legacy";
          };
          "safe/persist" = {
            type = "zfs_fs";
            mountpoint = "/persist";
            options.mountpoint = "legacy";
          };
          # ZFS misbehaves near 100% full; this reservation can be shrunk in an
          # emergency to free space: zfs set refreservation=none zroot/reserved
          "reserved" = {
            type = "zfs_fs";
            options = {
              canmount = "off";
              refreservation = "10G";
            };
          };
          # Released by the initrd before the root rollback on every boot and
          # restored after boot by zfs-space-guard (system/disk-space.nix),
          # which also creates it if missing.
          "reserved-boot" = {
            type = "zfs_fs";
            options = {
              canmount = "off";
              refreservation = "2G";
            };
          };
        };
      };

      zstorage = {
        type = "zpool";
        options = {
          ashift = "12";
          autotrim = "on";
        };
        rootFsOptions = {
          compression = "zstd";
          atime = "off";
          xattr = "sa";
          acltype = "posixacl";
          dnodesize = "auto";
          normalization = "formD";
          mountpoint = "none";
          canmount = "off";
          "com.sun:auto-snapshot" = "false";
          encryption = "aes-256-gcm";
          keyformat = "passphrase";
          # Install-time location; INSTALL.md switches this to
          # file:///persist/zfs/zstorage.key after the first mount.
          keylocation = "file:///tmp/zstorage.key";
        };
        datasets = {
          "games" = {
            type = "zfs_fs";
            mountpoint = "/games";
            options = {
              mountpoint = "legacy";
              recordsize = "1M";
            };
          };
          # Ollama model blobs: huge, re-downloadable, not replicated.
          "ollama-models" = {
            type = "zfs_fs";
            mountpoint = "/var/lib/ollama-models";
            options = {
              mountpoint = "legacy";
              recordsize = "1M";
            };
          };
          # Replication targets. syncoid creates backup/home and backup/persist
          # on its first run; they receive raw (still-encrypted) streams and are
          # never mounted.
          "backup" = {
            type = "zfs_fs";
            options.canmount = "off";
          };
          "reserved" = {
            type = "zfs_fs";
            options = {
              canmount = "off";
              refreservation = "20G";
            };
          };
        };
      };
    };
  };
}
