# Oracle Cloud notes

## Three kinds of information

InfraPulse keeps these separate, in the dashboard and in the Advisor:

| Kind | Where it comes from | Example | Shown? |
|---|---|---|---|
| **Instance allocation (verified)** | OCI Instance Metadata Service v2, `http://169.254.169.254/opc/v2/instance/` with the header `Authorization: Bearer Oracle` | Shape `VM.Standard.A1.Flex`, 4 OCPUs, 24 GB, region, availability domain | Yes, labelled **Verified** |
| **Guest OS resources** | Linux kernel: `/proc`, `/sys`, `sysinfo` | 4 logical CPUs, 23.4 GiB RAM, 45 GB root filesystem, current usage | Yes |
| **Tenancy quotas and Always Free allowance** | OCI APIs or the OCI Console only | "You have 2 OCPUs of A1 left" | **No** |

A VM cannot see what else exists in your tenancy, so InfraPulse never estimates your remaining free-tier allowance. Check **Governance & Administration → Limits, Quotas and Usage** in the OCI Console.

If DMI data says the machine is Oracle Cloud but the metadata service does not answer (for example because a firewall rule blocks `169.254.169.254`), the status is **Likely OCI** (inferred), and no instance values are shown.

### What is deliberately not shown

The metadata service also returns your SSH public keys, `user_data` (cloud-init scripts, which sometimes contain secrets), tags, and tenancy and compartment OCIDs. InfraPulse drops all of these and shortens the instance and image OCIDs.

### OCPUs vs vCPUs

On Ampere A1 shapes, 1 OCPU = 1 vCPU. On x86 shapes, 1 OCPU = 2 vCPUs (hardware threads). The Advisor shows both the OCI-reported OCPUs and the logical CPUs the guest OS sees.

### Always Free reminders

At the time of writing, Oracle's published Always Free compute includes Ampere A1 capacity equivalent to 4 OCPUs and 24 GB of memory per tenancy, up to two `VM.Standard.E2.1.Micro` instances, and a shared block-volume allowance. Oracle has also published a policy of reclaiming *idle* Always Free instances. Limits and policies change, so verify them in Oracle's current documentation. InfraPulse cannot check them for you.

InfraPulse marks `VM.Standard.A1.Flex` and `VM.Standard.E2.1.Micro` as "Always Free eligible shape". That describes the shape only, not your tenancy's usage.

## Networking requirements

### Mode 1: localhost only (default, nothing to configure)

InfraPulse listens on `127.0.0.1:8080`. Reach it through SSH, which is already allowed by the default security list:

```bash
ssh -L 8080:127.0.0.1:8080 ubuntu@<public-ip>
# browse to http://localhost:8080
```

The instance needs a public IP (or a bastion) for SSH, as usual.

### Mode 2: Tailscale (recommended for remote access)

Tailscale makes only **outbound** connections, so **no OCI ingress rules and no host firewall changes are needed**, and a public IP is not required for the dashboard.

1. Install Tailscale on the VM following Tailscale's official instructions for Ubuntu, then run `sudo tailscale up` and authenticate.
2. Pick one way to expose InfraPulse inside your tailnet:
   - **HTTPS through `tailscale serve` (best):** keep `INFRAPULSE_BIND=127.0.0.1:8080` and run
     ```bash
     sudo tailscale serve --bg 8080
     ```
     Browse to `https://<vm-name>.<your-tailnet>.ts.net`. This requires MagicDNS and HTTPS certificates to be enabled in the Tailscale admin console. Set `INFRAPULSE_SECURE_COOKIES=true` if you always use this URL.
   - **Bind to the Tailscale IP:** set `INFRAPULSE_BIND=100.x.y.z:8080` (from `tailscale ip -4`) and browse to `http://100.x.y.z:8080`. Traffic is encrypted by WireGuard even though the URL is plain HTTP.
3. Install Tailscale on your phone or PC and sign in to the same tailnet.

Use Tailscale ACLs if other people share your tailnet.

### Mode 3: public IP through Nginx (optional, least preferred)

Only use this if Tailscale is not an option. It requires changes in **three** places. InfraPulse and its scripts make none of them for you.

1. **Public IP.** The instance needs a public IPv4 address (ephemeral or reserved) on its VNIC, in a **public subnet**.
2. **Subnet routing.** The subnet's route table must have `0.0.0.0/0 → Internet Gateway`. (Default "public subnet" VCNs created by the wizard already do.)
3. **OCI ingress rule.** In the subnet's **Security List**, or in a **Network Security Group** attached to the VNIC, add a stateful ingress rule:
   - Source CIDR: **your own IP address `/32`**, not `0.0.0.0/0`
   - IP protocol: TCP, destination port `443`
4. **Host firewall.** Oracle's Ubuntu images ship with iptables rules that reject inbound traffic except SSH. Insert an accept rule *before* the final REJECT rule and save it:
   ```bash
   sudo iptables -L INPUT --line-numbers          # find the REJECT line number, e.g. 6
   sudo iptables -I INPUT 6 -p tcp --dport 443 -s <your-ip>/32 -m state --state NEW -j ACCEPT
   sudo netfilter-persistent save
   ```
   If you use `ufw` instead, allow the port there.
5. **Nginx** terminates TLS and proxies to InfraPulse, which stays on `127.0.0.1:8080`. See [SECURITY.md](SECURITY.md#public-access-through-nginx) for the configuration and the required InfraPulse settings.

### HTTPS without a domain name

- Plain `http://<public-ip>` sends your password and session cookie **unencrypted** across the internet. Do not do this.
- Certificates from public authorities are normally issued for domain names. Some now offer short-lived certificates for IP addresses, but support is limited and renewal is your responsibility.
- A **self-signed certificate** encrypts the connection but shows a browser warning. You must check the certificate fingerprint yourself the first time.
- **Tailscale** avoids all of this: `tailscale serve` provides a valid certificate for your `*.ts.net` name without you owning a domain.

## Metadata access notes

- InfraPulse uses IMDSv2 (`/opc/v2/`). It works when the legacy v1 endpoints are disabled on the instance.
- With `INFRAPULSE_OCI_METADATA=auto` (the default), the metadata service is queried only when `/sys/class/dmi/id/chassis_asset_tag` reads `OracleCloud.com`, so InfraPulse does not probe link-local addresses on other clouds or at home.
- Metadata is refreshed every 6 hours, or every 10 minutes while the status is "inferred".

## Future: OCI API integration

Seeing tenancy quotas or Always Free usage would need the OCI API with an API key or instance principal and a read-only IAM policy. That is intentionally **not implemented**. Basic functionality never needs OCI credentials. If it is added later, it should stay optional, read-only, and keep its credentials outside the SQLite database and out of every API response.
