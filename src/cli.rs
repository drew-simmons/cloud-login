use crate::Result;
use crate::color::Colorize;
use crate::process::env_flag;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::fmt;
use std::io::{self, IsTerminal};

const AFTER_HELP: &str = r#"Targets:
  dev           AWS profile, Azure subscription, or gcloud configuration
  azure:dev     Target on one provider (aws, azure, or google)
  azure         Picker for one provider
  -             Previous target

Environment:
  CLOUD_LOGIN_PROVIDERS         Comma-separated providers to use
                                (default: every provider with an installed CLI)
  CLOUD_LOGIN_HOME              State directory (default: $XDG_STATE_HOME/cloud-login)
  CLOUD_LOGIN_NO_REGISTRY       Skip Docker/Helm registry login
  CLOUD_LOGIN_NO_ADC            Skip Google Application Default Credentials
  CLOUD_LOGIN_AWS_REGISTRIES    Comma-separated ECR hosts or account IDs
  CLOUD_LOGIN_AZURE_REGISTRIES  Comma-separated ACR hosts or names
  CLOUD_LOGIN_GCP_REGISTRIES    Comma-separated Artifact Registry hosts or locations
  NO_COLOR                      Disable colored output

Install the hook once so `cloud-login` updates the current shell:
  eval "$(cloud-login init zsh)" # use bash or fish as appropriate"#;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Args, Debug, Default)]
pub struct Options {
    /// Skip Docker/Helm registry login
    #[arg(long, global = true)]
    pub no_registry: bool,

    /// Skip Google Application Default Credentials
    #[arg(long, global = true)]
    pub no_adc: bool,

    /// Registry host, AWS account ID, ACR name, or Google location; repeatable
    #[arg(
        short = 'r',
        long = "registry",
        global = true,
        value_name = "VALUE",
        value_delimiter = ',',
        value_parser = parse_registry
    )]
    pub registries: Vec<String>,

    /// Suppress progress and success output
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Emit machine-readable JSON where supported
    #[arg(long, global = true)]
    pub json: bool,

    /// Show commands and detailed cloud CLI failures
    #[arg(short, long, global = true)]
    pub verbose: bool,
}

impl Options {
    pub fn is_silent(&self) -> bool {
        self.quiet || self.json
    }

    pub fn skips_adc(&self) -> bool {
        self.no_adc || env_flag("CLOUD_LOGIN_NO_ADC")
    }

    pub fn skips_registry(&self) -> bool {
        self.no_registry || env_flag("CLOUD_LOGIN_NO_REGISTRY")
    }

    pub fn progress(&self, message: impl fmt::Display) {
        if !self.is_silent() && (self.verbose || io::stderr().is_terminal()) {
            eprintln!("{} {message}", "…".cyan().bold());
        }
    }

    pub fn notice(&self, message: impl fmt::Display) {
        if !self.is_silent() {
            eprintln!("{} {message}", "auth:".cyan().bold());
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "cloud-login",
    version,
    about = "Switch AWS profiles, Azure subscriptions, and Google Cloud configurations",
    after_help = AFTER_HELP,
    override_usage = "cloud-login [OPTIONS] [TARGET]\n       cloud-login [OPTIONS] <COMMAND>"
)]
pub struct Cli {
    #[command(flatten)]
    pub options: Options,

    /// Target to activate, or `-` to switch to the previous target
    pub target: Option<String>,

    #[command(subcommand)]
    pub command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
pub enum CliCommand {
    /// Print the active targets
    Current,

    /// List configured targets
    #[command(visible_alias = "ls")]
    List,

    #[command(flatten)]
    Target(TargetCommand),

    #[command(flatten)]
    Shell(ShellCommand),
}

#[derive(Debug, Subcommand)]
pub enum TargetCommand {
    /// Show identity and integration status
    Status {
        /// Target to inspect (default: every active target)
        target: Option<String>,
    },

    /// Diagnose configuration and credentials
    Doctor {
        /// Target to inspect (default: every active target)
        target: Option<String>,
    },

    /// Refresh cloud and registry authentication
    Login {
        /// Target to authenticate (default: the latest selection)
        target: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ShellCommand {
    /// Print a shell hook
    Init {
        #[arg(value_enum)]
        shell: Shell,
    },

    /// Print shell completions
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },

    /// Print the environment of the saved selections
    #[command(hide = true)]
    Env {
        #[arg(value_enum)]
        shell: Shell,
    },
}

fn parse_registry(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        Err("registry cannot be empty".into())
    } else {
        Ok(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    fn parse(values: &[&str]) -> clap::error::Result<Cli> {
        Cli::try_parse_from(std::iter::once("cloud-login").chain(values.iter().copied()))
    }

    #[test]
    fn parses_global_flags_in_any_position() {
        let cli = parse(&[
            "login",
            "--no-registry",
            "dev",
            "--registry=123,r.example.com",
        ])
        .unwrap();
        assert!(cli.options.no_registry);
        assert_eq!(cli.options.registries, ["123", "r.example.com"]);
        assert!(
            matches!(cli.command, Some(CliCommand::Target(TargetCommand::Login { target: Some(target) })) if target == "dev")
        );
    }

    #[test]
    fn accepts_previous_and_provider_targets() {
        for target in ["-", "gcp:", "azure:Pay As You Go"] {
            assert_eq!(parse(&[target]).unwrap().target.as_deref(), Some(target));
        }
    }

    #[test]
    fn rejects_invalid_arguments() {
        for (args, kind) in [
            (&["--quiet", "--verbose"][..], ErrorKind::ArgumentConflict),
            (&["--unknown"][..], ErrorKind::UnknownArgument),
            (&["--registry", " "][..], ErrorKind::ValueValidation),
        ] {
            assert_eq!(parse(args).unwrap_err().kind(), kind);
        }
    }
}
