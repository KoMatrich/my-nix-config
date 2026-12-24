# Remote desktop (Sunshine + Moonlight)

This PC runs [Sunshine](https://github.com/LizardByte/Sunshine); connect with
[Moonlight](https://moonlight-stream.org) (iOS, Android, Windows, macOS,
Linux). Both are open source. Config: `apps/remote-desktop.nix`.

It mirrors the real desktop, and is reachable over Tailscale only.

## First-time setup

1. On this PC open <https://localhost:47990> (self-signed certificate, accept
   it) and create a login. It is only for this settings page.
2. On the client: Tailscale on, install Moonlight, add the PC by address
   `100.123.171.86`. The automatically discovered "BLACK-BOX" entry uses the
   LAN address, which the firewall blocks.
3. Moonlight shows a PIN: enter it at <https://localhost:47990/pin>.

To pair while away from the PC, tunnel the page over SSH:
`ssh -L 47990:localhost:47990 komatrich@100.123.171.86`.

Remove a lost device under **Clients** on the same page.

## Best performance

- Codec: H.264 has the lowest latency here (the Intel encoder needs about 4 ms
  per 1080p frame, HEVC about 10 ms). Use HEVC on slow connections.
- 1080p, 60 fps. On home Wi-Fi 20-40 Mbps; on mobile data 5-10 Mbps.
- `tailscale status` should say `direct` for the client, not `relay`.

## When the PC is unattended

- **Screen off**: opening Moonlight turns it on (`remote-desktop-wake` user
  service). If the first try fails, wait a few seconds and tap again.
- **Locked**: type the password through Moonlight.
- **Suspended**: unreachable. GNOME suspends after 1 h idle on AC and 30 min
  on battery, except when `stay-awake` holds it (busy CPU, or lid closed on
  AC). See "Sleep and wake from the phone" in [CHEATSHEET.md](CHEATSHEET.md).
  It does not suspend during a stream.

## Troubleshooting

    systemctl --user status sunshine remote-desktop-wake
    journalctl --user -u sunshine -u remote-desktop-wake -f
