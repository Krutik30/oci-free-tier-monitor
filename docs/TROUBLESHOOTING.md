# Troubleshooting

Start with:

```bash
systemctl status infrapulse
journalctl -u infrapulse -n 100 --no-pager
curl -s http://127.0.0.1:8080/api/health
```

## Installation

| Symptom | Cause and fix |
|---|---|
| `no release location configured` | Pass `--release-url https://github.com/<owner>/<repo>/releases/latest/download`, or use `--tarball`. See [INSTALLATION.md](INSTALLATION.md#1-publish-a-release-once-per-version) |
| `download failed` (HTTP 404) | No release is published yet, the tag workflow failed, or the repository is private. Check the Releases page, or copy the archive with `scp` and use `--tarball` |
| `checksum mismatch` | Incomplete or tampered download. Delete the files and download again |
| `the binary does not run on this machine` | Wrong architecture, or glibc older than 2.35. Run `uname -m` and `ldd --version`; Ubuntu 22.04 or newer is required |
| `systemd is required` | The script needs a systemd host (it will not work inside most containers or WSL without systemd) |

## Service does not start

| Log message | Fix |
|---|---|
| `cannot listen on 127.0.0.1:8080` | Another program uses the port (`sudo ss -ltnp 'sport = :8080'`). Change `INFRAPULSE_BIND` |
| `cannot listen on 100.x.y.z:8080` | The Tailscale IP is not up yet at boot. Prefer `127.0.0.1` with `tailscale serve`, or add `After=tailscaled.service` in a drop-in (`sudo systemctl edit infrapulse`) |
| `cannot create data directory` / `cannot open database` | The data directory must belong to `infrapulse`: `sudo chown -R infrapulse:infrapulse /var/lib/infrapulse && sudo chmod 700 /var/lib/infrapulse` |
| `cannot read config file` | `sudo chown root:infrapulse /etc/infrapulse/infrapulse.env && sudo chmod 640 /etc/infrapulse/infrapulse.env` |
| `INFRAPULSE_BIND must be IP:PORT` | Use an IP address, not a hostname: `127.0.0.1:8080` |
| Killed / `oom-kill` | Hit `MemoryMax=160M` in the unit. This is unexpected; report it with the journal output. As a stopgap, raise the limit in a drop-in |

## Signing in

| Symptom | Fix |
|---|---|
| Forgot password | `sudo -u infrapulse /opt/infrapulse/infrapulse reset-password --config /etc/infrapulse/infrapulse.env` |
| Login "succeeds" but you return to the login form | The cookie is marked `Secure` but you are using plain HTTP (for example `INFRAPULSE_SECURE_COOKIES=true` with `http://100.x.y.z:8080`). Use HTTPS or set it to `auto` |
| `too many failed attempts` (HTTP 429) | Wait 15 minutes, or restart the service to clear the in-memory counter |
| Every user behind a proxy gets rate limited together | Set `INFRAPULSE_TRUST_PROXY=true` and make Nginx send `X-Forwarded-For $remote_addr` |
| API token gets 403 | Tokens are read-only. Changing settings, the password or tokens requires a dashboard session |

## Cannot reach the dashboard

1. On the VM, `curl http://127.0.0.1:8080/api/health` should work. If it does not, the service is the problem (see above).
2. **SSH tunnel:** `ssh -L 8080:127.0.0.1:8080 ubuntu@<ip>`, then browse to `http://localhost:8080` on **your PC**.
3. **Tailscale:** `tailscale status` on both ends; `tailscale serve status` on the VM.
4. **Public IP:** you need all of a public IP, an ingress rule in the Security List or NSG, an iptables accept rule *before* the REJECT rule, and Nginx running. See [ORACLE_CLOUD.md](ORACLE_CLOUD.md#mode-3-public-ip-through-nginx-optional-least-preferred).

## Data looks wrong or missing

| Symptom | Explanation |
|---|---|
| Charts say "No data yet" | History needs a few collection cycles. Check that `"collector": true` appears in `/api/health` |
| CPU shows 0% right after start | CPU usage is measured between two samples. Wait one interval |
| Oracle Cloud shows "Not detected" on OCI | Auto mode requires `/sys/class/dmi/id/chassis_asset_tag` to read `OracleCloud.com`. Set `INFRAPULSE_OCI_METADATA=on` to force a metadata query |
| Oracle Cloud shows "Likely OCI" | The metadata service is unreachable. Check `curl -s -H 'Authorization: Bearer Oracle' http://169.254.169.254/opc/v2/instance/ | head`. A local firewall may block 169.254.169.254 |
| Docker "cannot read the Docker socket" | Expected without the `docker` group. Read [SECURITY.md](SECURITY.md#optional-extra-visibility-and-its-cost) before granting it |
| Listening port shows "not visible to InfraPulse" | The socket belongs to another user. This is normal for an unprivileged monitor |
| Process user shows a number | The UID has no entry in `/etc/passwd` (for example a container user) |
| systemd list is empty | `systemctl` is missing or D-Bus is unavailable; the journal shows the error |
| Network throughput seems low | Totals exclude `lo`, `veth*`, `docker*`, `br-*` and `virbr*` to avoid double-counting container traffic |
| Public IP not listed | On OCI, public IPs are NAT-mapped and never appear on the VM's interfaces |
| Database growing | Lower the retention or raise the interval in Settings. Pruning runs hourly and reclaims space incrementally |

## Updates

`update.sh` restores the previous version automatically if the new one is unhealthy. Look at the journal output it prints. The pre-update database copy stays in `/var/lib/infrapulse/backup-before-update/` until the next update.

## CI / building

| Symptom | Fix |
|---|---|
| CI "Formatting" or "Clippy" step shows warnings | Both steps are informational. Run `cargo fmt` and fix lints when convenient |
| Build fails after a dependency release | No `Cargo.lock` has been committed yet, so CI resolves the newest compatible versions. Commit the `Cargo.lock` from a green build to pin them |
| `Tag vX does not match Cargo.toml version` | Bump `version` in `Cargo.toml` to match the tag |
