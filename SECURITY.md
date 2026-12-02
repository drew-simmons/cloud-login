# Security Policy

## Supported versions

Security fixes cover the latest released version of `cloud-login`. Upgrade
before you report a flaw that may already have a fix.

## Reporting a vulnerability

Report vulnerabilities through GitHub's private
[security advisory form](https://github.com/drew-simmons/cloud-login/security/advisories/new).

> [!WARNING]
> Do not open a public issue for suspected credential exposure, command
> injection, unsafe installer behavior, or an authentication bypass.

Include the affected version, operating system, steps to reproduce the issue,
expected behavior, and possible impact. Remove account, subscription, and
project IDs, target names, tokens, registry credentials, and all other secrets
from reports and logs.

You should receive an acknowledgment within seven days. Confirmed issues will be
coordinated privately until a fix and disclosure plan are available.

## Credential handling

`cloud-login` starts the cloud CLIs and passes registry tokens to Docker and
Helm over stdin. It does not read or write cloud credentials itself.

Two cloud CLIs store credentials inside the `cloud-login` state directory
(`$XDG_STATE_HOME/cloud-login` or `~/.local/state/cloud-login`):

- `azure/<subscription-id>` is an Azure CLI configuration directory. Azure CLI
  can keep access and refresh tokens there, in plain text on macOS and Linux.
- `gcp/<configuration>` holds Google Application Default Credentials, which
  include a refresh token in plain text.

`cloud-login` creates each of these directories with mode 0700. Do not commit,
sync, or share the state directory. The `state` file holds only target IDs.

`cloud-login` sends Azure and Google tokens only to registry hosts of the same
cloud. AWS accepts custom hosts, so check each host that you pass to
`--registry` or `CLOUD_LOGIN_AWS_REGISTRIES`.
