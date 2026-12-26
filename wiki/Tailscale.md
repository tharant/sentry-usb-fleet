# Tailscale

Sentry USB can join a **Tailscale** or **Headscale** tailnet so you can reach the Pi from your phone, laptop, or a fleet manager anywhere on the tailnet.

## In the Setup Wizard

On the **Network** step, turn on **Join this Pi to my tailnet**:

- **Tailscale Hostname** — the name shown in your tailnet. Leave it empty to use the device hostname.
- **Login Server** — leave it empty for Tailscale's hosted service. For Headscale, enter your coordination server URL, for example `https://headscale.example.com`.
- **Auth Key** — optional. A one-time Tailscale auth key or Headscale pre-auth key joins the Pi without a browser. It is used once and removed from the Pi after connecting; it is never written to `sentryusb.conf`, returned by the web API, or included in backups.
- **Tags** — optional comma-separated tags such as `tag:sentryusb`, if your tailnet ACLs use them.
- **Accept routes** — turn on when the archive is reached through a subnet router on your tailnet.
- **Use Tailscale MagicDNS** — off by default, because Sentry USB manages the Pi's own DNS. Turn it on only if the Pi must resolve MagicDNS names (for example an archive hostname that exists only in the tailnet).

A fresh apply installs Tailscale from Tailscale's official package repository, keeps its state on the writable `/mutable` partition, and starts the `tailscaled` service. Applying the settings needs internet access the first time.

## Browser sign-in

If you leave Auth Key empty, finish joining after setup:

1. Open **Settings → Network & Remote Access → Tailscale**.
2. Click **Connect**.
3. Open **Open the Tailscale sign-in page** (Tailscale hosted or your Headscale URL) and approve the Pi.
4. The connection row turns **Connected** and shows the Pi's tailnet IP and MagicDNS name.

The same connection row has **Disconnect** (stay signed in, stop the VPN) and **Sign out** (expire the login; the Pi must sign in again). Changing the Login Server to a different coordination server requires **Sign out** first.

## Settings

Everything from the wizard is on **Settings → Network & Remote Access → Tailscale**. These rows are marked **Restart** and wait for **Review & apply**:

- Tailscale VPN on/off
- Tailscale hostname
- Login server
- Tags
- Auth key (one-time)
- Accept routes
- Use MagicDNS

The connection status and **Connect / Disconnect / Sign out** buttons act immediately and do not need a restart.

## Security

- Any device on your tailnet can reach this Pi's web interface at `http://<tailnet-ip>` on port 80. Set a **Web Username** and **Web Password** under **Security & Privacy** before joining a shared tailnet.
- The tailnet is the access boundary: use tailnet ACLs to limit which devices can reach the Pi's port 80.
- Sentry USB does not enable Tailscale SSH, subnet routing, exit-node advertisement, or Tailscale Serve/Funnel.
- Tailscale's node state contains credentials and stays on `/mutable/.tailscale` (mode `0700`). It is not part of Sentry USB backups or diagnostics.

## Troubleshooting

- **Tailscale is not installed yet** — apply the Tailscale settings once with internet access; the setup run installs the package.
- **Sign in needed** — click **Restart sign-in** and open the link. Headscale users should check that the Login Server URL is reachable from the Pi and that the pre-auth key (if used) has not expired.
- **Disconnected** — check that the Pi has internet access to your coordination server, then click **Connect**.
- Logs: `journalctl -u tailscaled` and the connection status message under **Settings → Network & Remote Access → Tailscale**.
