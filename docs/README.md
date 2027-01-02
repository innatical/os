# Documentation

## Using innaticalOS

These are the same pages as in the **Manual** app. The desktop manual is for a computer you installed innaticalOS on. The server manual is for a machine that already runs Linux and got innaticalOS on top.

| Desktop | Server |
| --- | --- |
| [Finding your way around](manual/desktop/welcome.md) | [Getting to know your server](manual/server/welcome.md) |
| [Installing](manual/desktop/install.md) | [Installing](manual/server/install.md) |
| [Windows and displays](manual/desktop/windows.md) | [Services](manual/server/services.md) |
| [Getting apps](manual/desktop/apps.md) | [Files](manual/server/files.md) |
| [Files](manual/desktop/files.md) | [People](manual/server/people.md) |
| [Making it yours](manual/desktop/look.md) | [Reaching your server](manual/server/reaching.md) and [Tailscale](manual/server/tailscale.md) |
| [Wi-Fi, sound and devices](manual/desktop/devices.md) | [Secrets and passwords](manual/server/secrets.md) and [security](manual/server/security.md) |
| [Keyboard shortcuts](manual/desktop/shortcuts.md) | [Backups](manual/server/backups.md) |
| [Accounts and locking](manual/desktop/people.md) | [System updates](manual/server/updates.md) and [alerts](manual/server/alerts.md) |
| [Saving passwords](manual/desktop/passwords.md) | [Clusters](manual/server/clusters.md) |
| [What apps can see](manual/desktop/app-permissions.md) | [Deploying your own services](manual/server/deploys.md), [the deploy file](manual/server/deploy-file.md) and [moving from Kubernetes](manual/server/moving-from-kubernetes.md) |
| [How it protects you](manual/desktop/security.md) and [the recovery key](manual/desktop/recovery-key.md) | [Databases](manual/server/databases.md) and [moving one in](manual/server/moving-postgres.md) |
| [Keeping up to date](manual/desktop/updates.md) | [Jobs](manual/server/jobs.md), [projects](manual/server/projects.md), [domains](manual/server/domains.md) and [autoscaling](manual/server/autoscaling.md) |
| [The terminal](manual/desktop/terminal.md) | [Command line](manual/server/command-line.md), [Prometheus](manual/server/monitoring.md), [Terraform](manual/server/terraform.md) and [the config file](manual/server/config.md) |
| [When something goes wrong](manual/desktop/help.md) | [When something goes wrong](manual/server/help.md) |

## Making apps for it

- [Verified apps](apps/verified-apps.md) shows how to prove an AppImage is yours.
- [The app API](apps/app-api.md) lets Linux apps use things only innaticalOS has.
- [The SDK](../crates/innos-sdk/DESIGN.md) is for native apps.

## Working on innaticalOS itself

- [Developing innaticalOS](development/README.md) covers building, testing and releasing.
- [How the desktop fits together](development/architecture.md) covers its programs and how they talk to each other.
- [App permissions](development/permissions.md) and [services in apps](development/app-services.md) cover how apps are confined.
- [Search](development/search.md) covers what it finds and how the index works.
- [Building images](development/image.md) covers testing the desktop in a VM and on a PC.
- [Installing, updating and repairing](development/installer.md) covers the disk layout and how versions replace each other.
- [Disk encryption](development/encryption.md) covers how the disk unlocks and how the boot is signed.
