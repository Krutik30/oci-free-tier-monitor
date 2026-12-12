# Security

InfraPulse shows a lot about your server: services, ports, processes and resource usage. Treat the dashboard like an SSH login.

## Defaults

| Area | Default |
|---|---|
| Listen address | `127.0.0.1:8080` (localhost only) |
| Authentication | Required for every API route except `/api/health`, `/api/auth/login` and `/api/auth/logout` |
| Account | A single `admin` user. The initial password is random (20 characters), stored in a root-only file, and never printed to logs |
| Password storage | Argon2id (PHC string, per-password salt) |
| Sessions | 256-bit random id. Only its SHA-256 is stored. Cookie is `HttpOnly; SameSite=Strict`, plus `Secure` when HTTPS is detected or forced. Expires after 12 hours |
| CSRF | State-changing requests also need the `X-InfraPulse-CSRF` header, which other sites cannot add without CORS (InfraPulse enables no CORS) |
| Login abuse | 10 failed attempts per client IP per 15 minutes, then HTTP 429. Unknown usernames take the same time to reject |
| API tokens | Random, prefixed `ipt_`, shown once, stored only as SHA-256. **Read-only**: GET requests only. They cannot change settings, the password or tokens |
| Headers | `Content-Security-Policy` (scripts and styles only from the same origin, no inline code), `X-Frame-Options: DENY`, `nosniff`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` on API responses |
| Request size | 64 KB body limit |
| Files | `/var/lib/infrapulse` 0700, database 0600, config 0640 root:infrapulse |
| Process | Dedicated unprivileged `infrapulse` user with a hardened systemd unit: no capabilities, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `NoNewPrivileges`, `MemoryDenyWriteExecute`, restricted address families, and memory and task limits |

## Read-only by design

- No endpoint kills or controls processes, starts or stops services, or executes commands.
- InfraPulse runs a fixed list of read-only commands with fixed arguments: `systemctl list-units`, `ip -j addr`, `pg_isready`, `psql --version`, `nginx -v` and `redis-server --version`. No request data ever reaches a command line.
- SQLite is accessed only through typed queries in the server. The database file is never served.
- **Not exposed:** process command lines and environments (they often contain passwords), environment variables, file contents, OCI `user_data`, SSH keys, tags, and tenancy or compartment OCIDs. Instance and image OCIDs are shortened.
- `/api/health` is public and reports only status and version.

## Remote access

From most to least recommended:

1. **SSH tunnel.** Nothing to configure: `ssh -L 8080:127.0.0.1:8080 ubuntu@<vm>`.
2. **Tailscale.** Private and encrypted, with no open ports. Use `tailscale serve` for HTTPS, or bind to the Tailscale IP. See [ORACLE_CLOUD.md](ORACLE_CLOUD.md#mode-2-tailscale-recommended-for-remote-access).
3. **Public IP through Nginx with HTTPS**, limited to your own IP address. See below.

**Never** bind InfraPulse to `0.0.0.0` and open the port to the internet over plain HTTP: the password and session cookie would cross the network unencrypted. When InfraPulse is bound to a non-loopback address, it logs a warning at start-up and the dashboard shows one too.

### Public access through Nginx

Keep `INFRAPULSE_BIND=127.0.0.1:8080` and set:

```bash
INFRAPULSE_TRUST_PROXY=true      # use X-Forwarded-For from Nginx for rate limiting
INFRAPULSE_SECURE_COOKIES=true   # only send the cookie over HTTPS
```

Example `/etc/nginx/sites-available/infrapulse` with a self-signed certificate for a bare IP:

```nginx
server {
    listen 443 ssl;
    server_name _;

    ssl_certificate     /etc/nginx/ssl/infrapulse.crt;
    ssl_certificate_key /etc/nginx/ssl/infrapulse.key;

    # Strongly recommended: only your own address.
    allow <your-ip>;
    deny all;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        # Overwrite (do not append) so clients cannot spoof their address.
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto https;
    }
}
```

Create the certificate:

```bash
sudo mkdir -p /etc/nginx/ssl
sudo openssl req -x509 -newkey rsa:2048 -nodes -days 365 \
  -keyout /etc/nginx/ssl/infrapulse.key -out /etc/nginx/ssl/infrapulse.crt \
  -subj "/CN=infrapulse" -addext "subjectAltName=IP:<public-ip>"
sudo chmod 600 /etc/nginx/ssl/infrapulse.key
```

Then enable the site, run `sudo nginx -t && sudo systemctl reload nginx`, and open port 443 for your IP only in the OCI Security List or NSG and in iptables (see [ORACLE_CLOUD.md](ORACLE_CLOUD.md#mode-3-public-ip-through-nginx-optional-least-preferred)). Your browser will warn about the self-signed certificate. Compare its fingerprint with `openssl x509 -noout -fingerprint -sha256 -in /etc/nginx/ssl/infrapulse.crt` before accepting it.

## Optional extra visibility, and its cost

| You want | You would grant | Risk |
|---|---|---|
| Docker containers | `SupplementaryGroups=docker` | Root-equivalent: anyone who controls InfraPulse could control Docker |
| Owner process of every listening port, and other users' process details | `CAP_SYS_PTRACE` / `CAP_DAC_READ_SEARCH` | Lets the process read other processes' memory maps and files |

InfraPulse works without either. Without them, the dashboard says "not visible to InfraPulse" instead of failing.

## Operational checklist

- Change the initial password and delete `/etc/infrapulse/initial-admin-password`.
- Keep the bind address on localhost or Tailscale.
- Give every integration its own API token and revoke tokens you no longer use.
- Keep Ubuntu updated (`unattended-upgrades` is on by default) and update InfraPulse with `update.sh`.
- Back up `/var/lib/infrapulse/infrapulse.db` if the history matters to you.

## Known limitations

- There is one admin account and no roles. This is intentional for a personal tool.
- There is no built-in TLS. Use Tailscale or a reverse proxy.
- Rate limiting is per IP and in memory, so it resets when the service restarts.
- The code has not had an independent security audit.
