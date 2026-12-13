# Disk layout

Two disks, two ZFS pools, "erase your darlings" style
([grahamc's blog post](https://grahamc.com/blog/erase-your-darlings/)):
the root filesystem is rolled back to an empty snapshot on **every boot**.
Only explicitly persisted state survives.

## Physical layout

| Device | Size | Speed | Contents |
|---|---|---|---|
| `/dev/nvme0n1` | 256 GB | fast | 1 GB ESP (`/boot`) + pool **`zroot`** |
| `/dev/sda` | 512 GB | slow (SATA) | pool **`zstorage`** |
| USB HDD (Toshiba MQ01ABF050) | 500 GB | slow (USB) | pool **`zusb`** — offline backup, plugged in occasionally |

## Pool `zroot` (NVMe — the system runs from here)

| Dataset | Mounted at | Fate |
|---|---|---|
| `zroot/local/root` | `/` | **Erased on every boot** (rollback to `@blank` in initrd) |
| `zroot/local/nix` | `/nix` | Persistent; not backed up (rebuildable from this flake) |
| `zroot/safe/home` | `/home` | Persistent; snapshotted every 15 min; replicated to SSD |
| `zroot/safe/persist` | `/persist` | Persistent; snapshotted every 15 min; replicated to SSD |
| `zroot/local/cache` | `~/.cache` | Persistent; **not** snapshotted or replicated (disposable) |
| `zroot/local/docker` | `~/.local/share/docker` | Rootless Docker data root; **not** snapshotted or replicated (images re-pull) |
| `zroot/local/vms` | `~/VMs` | quickemu/test VM disks; **not** snapshotted or replicated (recreatable) |
| `zroot/local/unity` | `~/Unity/Hub/Editor` | Unity editor installs; **not** snapshotted or replicated (Hub re-downloads) |
| `zroot/reserved` | — | 10 GB emergency reservation, manual (see below) |
| `zroot/reserved-boot` | — | 2 GB, released by the initrd every boot, restored after (see below) |

## Pool `zstorage` (SATA SSD — games + backups)

| Dataset | Mounted at | Fate |
|---|---|---|
| `zstorage/games` | `/games` | Steam library; **not** replicated (games are re-downloadable) |
| `zstorage/ollama-models` | `/var/lib/ollama-models` | Ollama model blobs; **not** replicated (re-downloadable) |
| `zstorage/backup/home` | never mounted | Encrypted replica of `zroot/safe/home` |
| `zstorage/backup/persist` | never mounted | Encrypted replica of `zroot/safe/persist` |
| `zstorage/reserved` | — | 20 GB emergency reservation |

`/games` and `/var/lib/ollama-models` are mounted `nofail`: if the SSD dies,
the system still boots (ollama then refuses to start instead of
re-downloading models onto the NVMe).

## Pool `zusb` (external USB HDD — offline backup)

| Dataset | Mounted at | Fate |
|---|---|---|
| `zusb/backup/home` | never mounted | Encrypted replica of `zroot/safe/home` |
| `zusb/backup/persist` | never mounted | Encrypted replica of `zroot/safe/persist` (includes `/etc/nixos`) |

Only imported while a backup runs: plugging the drive in starts
`zbackup-usb.service`, which imports the pool, replicates, prunes, exports it
and powers the disk off, then sends a desktop notification ("safe to
unplug"). The pool has `cachefile=none`, so it is never imported at boot.
Retention: 30 dailies plus the newest frequent/hourly snapshot (the
incremental base for the next run). Config: `system/usb-backup.nix`.

## What survives what

| Event | Result |
|---|---|
| Reboot | Everything on `/` outside persisted paths is gone (that's the point). `/home`, `/persist`, `/nix`, `/games` untouched. |
| Accidental `rm` in /home | Restore from 15-min snapshots (see RECOVERY.md), up to 7 days back on the NVMe, 30 days + 3 monthly from the SSD replica. |
| NVMe dies | Reinstall on new disk; `/home` + `/persist` restored from `zstorage/backup/*` — at most ~15 min of work lost. Games re-download. |
| SATA SSD dies | Nothing important lost. System runs fine; replication timers fail loudly until the disk is replaced. Games and ComfyUI models re-download. |
| Both die at once | Restore `/home` + `/persist` from the USB HDD (`zusb`) — as fresh as the last time it was plugged in. See RECOVERY.md. |
| USB HDD dies / is lost | Nothing lost (the data on it is encrypted). Set up a new drive per RECOVERY.md. |

## Redundancy model

- **sanoid** snapshots `zroot/safe/{home,persist}` every 15 minutes.
  Retention on the source: 16 × 15 min, 24 hourly, 7 daily (kept short so
  deleted files stop pinning NVMe space; the replica keeps the long history).
- **syncoid** replicates those snapshots to `zstorage/backup/*` every
  15 minutes (offset by 5 min). Retention on the backup: 72 hourly,
  30 daily, 3 monthly.
- Replication uses **raw sends**: the copies on the SSD stay encrypted and
  the backup pool never has keys loaded.
- Config: `system/replication.nix`. Status: `zbackup-status` alias.
- **Offline copy**: on plug-in, syncoid raw-sends the same datasets to the
  USB HDD (`zusb`). It runs with `--create-bookmark`, leaving a bookmark on
  the source so the next run stays incremental even if the drive was
  unplugged longer than the 7-day source retention. Status:
  `zbackup-usb-status`; run manually: `zbackup-usb`.

## Encryption / key model

Both pools use ZFS native encryption (aes-256-gcm) with the **same passphrase**:

```
boot ──> type passphrase once ──> unlocks zroot (keylocation=prompt)
                                        │
                                        └─> /persist mounts ──> zstorage key
                                            read from /persist/zfs/zstorage.key
                                            (file content = the passphrase)
```

Because the keyfile's content *is* the passphrase, `zstorage` remains
recoverable with `zfs load-key -L prompt zstorage` even if the NVMe (and
thus the keyfile) is destroyed.

## Persisted state

- `/persist` bind-mount list: `apps/impermanence.nix` (system state like
  logs, NetworkManager connections, the flake itself at `/etc/nixos`).
- User password hashes: `/persist/passwords/{root,komatrich}` (not in git).
- zstorage keyfile: `/persist/zfs/zstorage.key` (not in git).
- Run `fsdiff` to list everything on `/` that would be erased by a reboot —
  if something in the output matters, add it to `apps/impermanence.nix`.

## Emergency: pool full

ZFS degrades badly at ~100% full. Both pools carry an unmountable `reserved`
dataset you can shrink to instantly free space:

```sh
sudo zfs set refreservation=none zroot/reserved   # frees 10 GB
```

Then clean up (old snapshots, `gc` alias) and restore the reservation.

The boot path protects itself with a second, smaller reservation:
`zroot/reserved-boot` (2 GB) is released by the initrd right before the
`@blank` rollback, so a pool that filled up during the last session still
has room for the rollback and the mounts. `zfs-space-guard`
(`system/disk-space.nix`, at boot + every 15 min) recreates it if missing,
restores both reservations, and notifies if it cannot (pool still full) or
if the rollback failed. If stage 1 fails anyway, the initrd drops to a root
shell — see RECOVERY.md, "Pool is 100% full".

`~/.cache` and the rootless Docker data root live on their own
`zroot/local/*` datasets (mounted `nofail` by `system/disk-space.nix`), so
caches and image layers are never pinned by the 15-minute snapshots.
