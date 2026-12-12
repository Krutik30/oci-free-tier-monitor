# Installation

This covers publishing a release from your repository, installing on an Oracle Cloud Ubuntu VM, updating, uninstalling and recovering.

The VM needs **no Rust, Cargo, Node.js or npm**. It needs systemd, `curl`, `tar` and `sha256sum`, which Ubuntu already includes.

**Supported targets:** Ubuntu 22.04 and 24.04 (glibc 2.35 or newer) on `x86_64` (amd64) or `aarch64` (arm64, Oracle Ampere A1). Older distributions are not supported by the prebuilt binaries.

## 1. Publish a release (once per version)

Releases are built by GitHub Actions in your own repository. InfraPulse does not ship a release URL of its own.

1. Push this project to a GitHub repository.
2. Wait for the **CI** workflow to pass: it builds, runs the tests and runs an end-to-end smoke test.
3. Set `version` in `Cargo.toml` (for example `0.1.0`), commit, then tag and push:
   ```bash
   git tag v0.1.0
   git push origin v0.1.0
   ```
4. The **Release** workflow builds the amd64 and arm64 binaries, checks that both start, and publishes a GitHub Release containing:
   - `infrapulse-linux-amd64.tar.gz`
   - `infrapulse-linux-arm64.tar.gz`
   - `install.sh`, `update.sh`, `uninstall.sh`
   - `SHA256SUMS`

Your release base URL is then:

```
https://github.com/<owner>/<repo>/releases/latest/download
```

(or `.../releases/download/v0.1.0` for a fixed version). This is the only place a URL needs configuring: pass it with `--release-url`, or set `RELEASE_BASE_URL_DEFAULT` at the top of `deploy/install.sh`.

> **Private repositories:** release assets in private repositories cannot be downloaded with plain `curl`. Either make the repository public, or download the archive yourself and use `--tarball` (see option B).

## 2. Install

SSH into the VM first: `ssh ubuntu@<public-ip>`.

### Option A: download from the release (recommended)

```bash
BASE=https://github.com/<owner>/<repo>/releases/latest/download
curl -fsSLO "$BASE/install.sh"
curl -fsSLO "$BASE/SHA256SUMS"
sha256sum -c --ignore-missing SHA256SUMS   # must print: install.sh: OK
less install.sh                            # read what you are about to run as root
sudo bash install.sh --release-url "$BASE"
```

### Option B: copy the archive yourself

From your PC (download the archive for your VM's architecture from the release page):

```bash
scp infrapulse-linux-arm64.tar.gz ubuntu@<public-ip>:
```

On the VM:

```bash
tar -xzf infrapulse-linux-arm64.tar.gz
sudo ./infrapulse/install.sh
```

### What `install.sh` does

| Step | Action |
|---|---|
| 1 | Checks for root, Linux, systemd and the required tools |
| 2 | Detects the architecture with `uname -m` (`x86_64` → amd64, `aarch64` → arm64) |
| 3 | Downloads `infrapulse-linux-<arch>.tar.gz` and `SHA256SUMS`, verifies the checksum and extracts it (or uses the local files) |
| 4 | Confirms the binary runs on this machine (`infrapulse version`) |
| 5 | Creates the system user and group `infrapulse` (no login shell, no home directory) |
| 6 | Creates `/opt/infrapulse` (root, 0755), `/etc/infrapulse` (root:infrapulse, 0750) and `/var/lib/infrapulse` (infrapulse, 0700) |
| 7 | Installs the binary, scripts and docs to `/opt/infrapulse` |
| 8 | Writes `/etc/infrapulse/infrapulse.env` **only if it does not exist** (mode 0640) |
| 9 | Runs `infrapulse init` as the service user: creates the SQLite database (0600), applies migrations and creates the `admin` account with a random password. The password goes to `/etc/infrapulse/initial-admin-password` (root only, 0600), never to the terminal or logs |
| 10 | Installs `/etc/systemd/system/infrapulse.service`, enables it at boot and starts it |
| 11 | Waits for `/api/health` and prints how to connect |

The script never opens firewall ports, never edits OCI networking and never prints the password. Re-running it upgrades the binary and keeps your configuration and data.

Options: `--bind 100.x.y.z:8080` (listen address for a new config), `--no-start`, `--tarball FILE`, `--release-url URL`.

## 3. First sign-in

```bash
sudo cat /etc/infrapulse/initial-admin-password
```

Open the dashboard using one of the access methods in [SECURITY.md](SECURITY.md#remote-access). The simplest is an SSH tunnel from your PC:

```bash
ssh -L 8080:127.0.0.1:8080 ubuntu@<public-ip>
```

Then browse to <http://localhost:8080>, sign in as `admin`, change the password under **Settings**, and delete the file:

```bash
sudo rm /etc/infrapulse/initial-admin-password
```

## 4. Configuration

Edit `/etc/infrapulse/infrapulse.env`, then run `sudo systemctl restart infrapulse`. Every variable is documented in that file. Check the effective configuration with:

```bash
sudo -u infrapulse /opt/infrapulse/infrapulse check-config --config /etc/infrapulse/infrapulse.env
```

Collection interval, retention and alert thresholds are seeded from the file on first start. After that, change them on the **Settings** page, where they are stored in SQLite.

### Optional: Docker visibility

InfraPulse reads the Docker socket only if its user is allowed to. Membership of the `docker` group is **equivalent to root**. Grant it only if you accept that:

```bash
sudo systemctl edit infrapulse
# add:
# [Service]
# SupplementaryGroups=docker
sudo systemctl restart infrapulse
```

## 5. Update

```bash
sudo /opt/infrapulse/update.sh
```

The script downloads the latest release from the URL saved at install time (`/etc/infrapulse/install.conf`), verifies it and stops the service. It keeps the previous binary as `infrapulse.previous` and copies the database to `/var/lib/infrapulse/backup-before-update/` before installing the new version. If `/api/health` does not answer within 20 seconds, it restores the previous binary and database automatically.

`/etc/infrapulse/infrapulse.env` and `/var/lib/infrapulse` are never replaced. Drop-in overrides created with `systemctl edit` survive updates.

Options: `--release-url URL` (for example a specific version), `--tarball FILE`, `--force`.

## 6. Uninstall

```bash
sudo /opt/infrapulse/uninstall.sh              # asks whether to delete your data
sudo /opt/infrapulse/uninstall.sh --keep-data  # keep config, history and user
sudo /opt/infrapulse/uninstall.sh --purge      # remove everything
```

The service and `/opt/infrapulse` are always removed. Configuration (`/etc/infrapulse`), data (`/var/lib/infrapulse`) and the `infrapulse` user are removed only when you type `delete` at the prompt or pass `--purge`.

## 7. Recovery

| Problem | Fix |
|---|---|
| Forgot the admin password | `sudo -u infrapulse /opt/infrapulse/infrapulse reset-password --config /etc/infrapulse/infrapulse.env` prints a new password and signs out all sessions |
| Update broke something | `update.sh` rolls back automatically. To do it by hand: `sudo systemctl stop infrapulse`, copy `/opt/infrapulse/infrapulse.previous` over `/opt/infrapulse/infrapulse`, copy the files from `/var/lib/infrapulse/backup-before-update/` back to `/var/lib/infrapulse/`, then start the service |
| Corrupted or unwanted history | `sudo systemctl stop infrapulse && sudo rm /var/lib/infrapulse/infrapulse.db*`, then run `sudo /opt/infrapulse/install.sh` again (it creates a fresh database and a new admin password) |
| Broken config file | Compare it with `/opt/infrapulse/infrapulse.env.example`, or delete it and re-run `install.sh` to regenerate it |

## 8. Developing on Windows

The code is written to build in GitHub Actions; a local toolchain is optional. If you later install Rust in WSL, you can run:

```bash
cargo test
cargo run          # http://127.0.0.1:8080, data in ./data
scripts/smoke-test.sh target/debug/infrapulse
```

With no config file, `cargo run` stores data in `./data` and writes the generated admin password to `./data/initial-admin-password`.
