# cloud-login

[![CI](https://img.shields.io/github/actions/workflow/status/drew-simmons/cloud-login/ci.yml?branch=main&label=CI)](https://github.com/drew-simmons/cloud-login/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/drew-simmons/cloud-login?label=release)](https://github.com/drew-simmons/cloud-login/releases/latest)
[![License](https://img.shields.io/github/license/drew-simmons/cloud-login)](LICENSE)

`cloud-login` switches AWS profiles, Azure subscriptions, and Google Cloud
configurations from one searchable picker. It checks credentials when you
switch, opens sign-in when needed, and signs Docker and Helm in to the matching
container registry. Each terminal keeps its own selection.

Every cloud is optional. Use one, two, or all three.

## Install

### Installer (macOS and Linux)

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/drew-simmons/cloud-login/releases/latest/download/cloud-login-installer.sh \
  | sh
```

> [!NOTE]
> The installer downloads a prebuilt release and checks its SHA-256 checksum.
> You can also download archives and checksums from
> [GitHub Releases](https://github.com/drew-simmons/cloud-login/releases).

### Build from source

Building from source requires Rust 1.88 or newer:

```sh
git clone https://github.com/drew-simmons/cloud-login.git
cd cloud-login
cargo install --path . --locked
```

### Supported release targets

| Platform | Architectures |
| --- | --- |
| macOS | Apple Silicon (`aarch64`), Intel (`x86_64`) |
| Linux with glibc | `aarch64`, `x86_64` |
| Linux with musl/Alpine | `x86_64` |

## Requirements

Install the CLI of each cloud that you use, then set it up once:

| Cloud | CLI | Targets | First setup |
| --- | --- | --- | --- |
| AWS | AWS CLI v2 (`aws`) | Profiles | `aws configure sso` |
| Azure | Azure CLI (`az`) | Subscriptions | `az login` |
| Google Cloud | Google Cloud CLI (`gcloud`) | Configurations | `gcloud init` |

Docker and Helm are needed only for registry sign-in. The shell hook supports
Bash, Zsh, and Fish.

### Choose your clouds

`cloud-login` uses each cloud whose CLI is in `PATH`. To ignore an installed
CLI, list the clouds that you want:

```sh
export CLOUD_LOGIN_PROVIDERS=aws,azure
```

`cloud-login` never runs the CLI of a disabled cloud or changes its variables.

## Shell setup

> [!IMPORTANT]
> Install the shell hook so `cloud-login` can update the current shell. Without
> it, `cloud-login` can check and sign in a target, but the target does not stay
> active after the command exits.

**Zsh** (`~/.zshrc`):

```sh
eval "$(cloud-login init zsh)"
```

**Bash** (`~/.bashrc`):

```sh
eval "$(cloud-login init bash)"
```

**Fish** (`~/.config/fish/conf.d/cloud-login.fish`):

```fish
cloud-login init fish | source
```

Restart the shell after you add the hook. New shells restore the last selection
of each cloud.

To load completions, add the matching command to your shell configuration. In
Zsh, add it after `compinit`:

```sh
eval "$(cloud-login completions zsh)" # or bash
```

```fish
cloud-login completions fish | source
```

## Usage

```text
cloud-login [options]                  Search all clouds and select a target
cloud-login [options] azure            Search one cloud (aws, azure, or google)
cloud-login [options] <name>           Switch by name
cloud-login [options] azure:<name>     Switch by name on one cloud
cloud-login [options] -                Switch back to the previous target
cloud-login current                    Print the active targets
cloud-login list                       List configured targets
cloud-login status [target]            Show identity and integration status
cloud-login doctor [target]            Diagnose configuration and credentials
cloud-login login [options] [target]   Sign in again and refresh registries
cloud-login completions <shell>        Generate Bash, Zsh, or Fish completions
```

`gcp` and `google` mean the same cloud. With `status`, `doctor`, and `login`, a
cloud name means its active target. If a target itself is named `aws`, use
`aws:aws`.

If a name exists on several clouds, add the prefix. Azure subscriptions also
accept their ID.

Each cloud keeps its own active target. Switching Azure does not change AWS or
Google Cloud. `current`, `status`, and `doctor` cover every active target by
default. `login` uses the latest selection.

Common options:

```text
--no-registry             Skip Docker and Helm registry sign-in
--no-adc                  Skip Google Application Default Credentials
-r, --registry <value>    Registry to sign in to; repeatable
-q, --quiet               Suppress progress and success output
--json                    Emit JSON where supported
-v, --verbose             Show commands and detailed CLI failures
```

Examples:

```sh
cloud-login aws:dev
cloud-login "azure:Pay As You Go"
cloud-login gcp:lab --no-adc
cloud-login aws:dev --registry 123456789012
cloud-login status --json
```

## What a switch changes

| Cloud | Variables set |
| --- | --- |
| AWS | `AWS_PROFILE`, `AWS_DEFAULT_PROFILE` |
| Azure | `AZURE_CONFIG_DIR`, `AZURE_EXTENSION_DIR`, `ARM_SUBSCRIPTION_ID`, `ARM_TENANT_ID` |
| Google Cloud | `CLOUDSDK_ACTIVE_CONFIG_NAME`, `GOOGLE_CLOUD_PROJECT`, `GOOGLE_APPLICATION_CREDENTIALS` |

The hook also sets `CLOUD_LOGIN_CURRENT`, and `CLOUD_LOGIN_AZURE_BASE_DIR` for
Azure. It removes variables that would override the selection:

- AWS: static credential variables such as `AWS_ACCESS_KEY_ID`.
- Google Cloud: `CLOUDSDK_CORE_ACCOUNT`, `CLOUDSDK_CORE_PROJECT`,
  `CLOUDSDK_AUTH_ACCESS_TOKEN`, and `CLOUDSDK_AUTH_ACCESS_TOKEN_FILE`.

### Azure

Azure CLI has no variable that selects a subscription. `cloud-login` gives each
subscription its own Azure CLI directory, so terminals stay independent. Each
subscription needs one sign-in the first time you select it.

Run `az login` in a shell without an active Azure target to find new
subscriptions. Service principals and managed identities need a manual sign-in.

### Google Cloud

Terraform and Google SDKs use Application Default Credentials (ADC), which are
separate from the `gcloud` sign-in. `cloud-login` keeps one ADC file for each
configuration. The first switch can open a second browser sign-in.

Use `--no-adc` or `CLOUD_LOGIN_NO_ADC=1` to skip ADC. `cloud-login` does not
manage ADC for service accounts.

> [!WARNING]
> Azure CLI and `gcloud` store tokens in the `cloud-login` state directory. See
> [SECURITY.md](SECURITY.md#credential-handling).

## Container registries

After each switch, `cloud-login` signs Docker and Helm in to these registries:

| Cloud | Default registries | `--registry` also accepts |
| --- | --- | --- |
| AWS | ECR for the account and region | Account ID or custom host |
| Azure | Every registry that `az acr list` returns | Registry name |
| Google Cloud | Artifact Registry for the configured region | Location, such as `us` |

`cloud-login` rejects a registry host that belongs to another cloud. Azure and
Google Cloud also reject custom hosts.

If Docker or Helm maps a registry to the `ecr-login`, `gcloud`, or `gcr`
credential helper, `cloud-login` checks that helper and skips the token login.
It reads Docker's `config.json` and Helm's registry configuration separately.

If Helm's macOS Keychain helper reports duplicate item error `-25299`,
`cloud-login` logs out from that registry and retries once.

## Environment variables

| Variable | Effect |
| --- | --- |
| `CLOUD_LOGIN_PROVIDERS` | Clouds to use: `aws`, `azure`, `gcp` |
| `CLOUD_LOGIN_HOME` | State directory |
| `CLOUD_LOGIN_NO_REGISTRY` | Skip registry sign-in |
| `CLOUD_LOGIN_NO_ADC` | Skip Application Default Credentials |
| `CLOUD_LOGIN_AWS_REGISTRIES` | Comma-separated AWS registries |
| `CLOUD_LOGIN_AZURE_REGISTRIES` | Comma-separated Azure registries |
| `CLOUD_LOGIN_GCP_REGISTRIES` | Comma-separated Google Cloud registries |
| `NO_COLOR` | Disable colored output |

The default state directory is `$XDG_STATE_HOME/cloud-login`, or
`~/.local/state/cloud-login`.

## Move from awswap

`cloud-login` does not read awswap state or `AWSWAP_*` variables.

1. Replace the `awswap init` hook with the `cloud-login init` hook.
2. Replace `--no-ecr` with `--no-registry`.
3. Rename `AWSWAP_NO_ECR` to `CLOUD_LOGIN_NO_REGISTRY`.
4. Rename `AWSWAP_ECR_REGISTRIES` to `CLOUD_LOGIN_AWS_REGISTRIES`.
5. Update scripts that read JSON. `profile` is now `name`, and `current` and
   `status` return arrays.

## Upgrade and uninstall

Rerun the installer command from [Install](#install) to upgrade.

To uninstall, remove the shell hook, the binary, and the state directory. The
state directory can hold Azure and Google tokens:

```sh
rm "${CARGO_HOME:-$HOME/.cargo}/bin/cloud-login"
rm -r "${XDG_STATE_HOME:-$HOME/.local/state}/cloud-login"
```

## Troubleshooting

Run `cloud-login doctor` first.

- If a target does not persist, install the shell hook and start a new shell.
- If a cloud is missing, check that its CLI is in `PATH` and that
  `CLOUD_LOGIN_PROVIDERS` includes it.
- If registry sign-in fails and you do not need it, use `--no-registry`.
- Add `--verbose` to see the original CLI error.

## Development

The project uses Rust 1.88.0. Before submitting a change, run:

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
cargo package --locked --allow-dirty
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidance,
[SECURITY.md](SECURITY.md) for vulnerability reporting, and
[RELEASING.md](RELEASING.md) for maintainer release steps.

## License

MIT
