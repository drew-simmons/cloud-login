mod aws;
mod azure;
mod gcp;

use crate::process::{EnvChange, command_exists, env_list};
use crate::report::DoctorCheck;
use crate::{Options, Result};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Aws,
    Azure,
    Gcp,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Aws, Self::Azure, Self::Gcp];

    pub fn cloud(self) -> &'static dyn CloudProvider {
        match self {
            Self::Aws => &aws::Aws,
            Self::Azure => &azure::Azure,
            Self::Gcp => &gcp::Gcp,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Aws => "aws",
            Self::Azure => "azure",
            Self::Gcp => "gcp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Aws => "AWS",
            Self::Azure => "Azure",
            Self::Gcp => "Google Cloud",
        }
    }

    pub fn cli(self) -> &'static str {
        match self {
            Self::Aws => "aws",
            Self::Azure => "az",
            Self::Gcp => "gcloud",
        }
    }

    pub fn setup_command(self) -> &'static str {
        match self {
            Self::Aws => "aws configure sso",
            Self::Azure => "az login",
            Self::Gcp => "gcloud init",
        }
    }

    pub fn registries_variable(self) -> &'static str {
        match self {
            Self::Aws => "CLOUD_LOGIN_AWS_REGISTRIES",
            Self::Azure => "CLOUD_LOGIN_AZURE_REGISTRIES",
            Self::Gcp => "CLOUD_LOGIN_GCP_REGISTRIES",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        let key = if key == "google" { "gcp" } else { key };
        Self::ALL.into_iter().find(|provider| provider.key() == key)
    }
}

/// A provider and the stable ID of one of its targets, stored as `aws:dev`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selection {
    pub provider: Provider,
    pub id: String,
}

impl Selection {
    pub fn parse(value: &str) -> Option<Self> {
        let (key, id) = value.split_once(':')?;
        let provider = Provider::parse(key)?;
        (!id.is_empty()).then(|| Self {
            provider,
            id: id.to_string(),
        })
    }
}

impl fmt::Display for Selection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.provider.key(), self.id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignIn {
    AwsSso,
    AwsLogin,
    Browser,
    Manual,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub provider: Provider,
    pub id: String,
    pub name: String,
    pub region: Option<String>,
    /// AWS account ID, Azure subscription ID, or Google Cloud project ID.
    pub account: Option<String>,
    pub principal: Option<String>,
    pub tenant: Option<String>,
    /// Azure cloud name, such as `AzureUSGovernment`.
    pub environment: Option<String>,
    pub auth: &'static str,
    pub sign_in: SignIn,
}

impl Target {
    pub fn new(provider: Provider, id: &str) -> Self {
        Self {
            provider,
            id: id.to_string(),
            name: id.to_string(),
            region: None,
            account: None,
            principal: None,
            tenant: None,
            environment: None,
            auth: "credentials",
            sign_in: SignIn::Manual,
        }
    }

    pub fn selection(&self) -> Selection {
        Selection {
            provider: self.provider,
            id: self.id.clone(),
        }
    }

    pub fn qualified_name(&self) -> String {
        format!("{}:{}", self.provider.key(), self.name)
    }

    pub fn login_command(&self) -> String {
        let name = crate::shell::quote_if_needed(&self.qualified_name());
        format!("cloud-login login {name}")
    }

    pub fn matches(&self, name: &str) -> bool {
        self.name == name || self.id == name
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Identity {
    pub account: String,
    pub principal: String,
}

impl Identity {
    pub fn display_name(&self) -> &str {
        self.principal
            .split_once(":assumed-role/")
            .or_else(|| self.principal.rsplit_once('/'))
            .map_or(&self.principal, |(_, value)| value)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum AuthError {
    /// Signing in again can fix this.
    SignInRequired(String),
    Other(String),
}

impl From<AuthError> for String {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::SignInRequired(message) | AuthError::Other(message) => message,
        }
    }
}

impl From<String> for AuthError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

pub type AuthResult<T> = std::result::Result<T, AuthError>;

pub struct Credential {
    pub username: &'static str,
    pub password: Vec<u8>,
}

pub trait CloudProvider {
    fn discover(&self) -> Result<Vec<Target>>;

    /// Finds a saved target without running the provider's CLI, because shell
    /// startup calls this.
    fn restore(&self, id: &str) -> Result<Option<Target>> {
        Ok(self.discover()?.into_iter().find(|target| target.id == id))
    }

    /// The target that this shell's environment selects.
    fn shell_target_id(&self) -> Option<String>;

    fn cli_environment(&self, target: &Target) -> Result<Vec<EnvChange>>;

    fn shell_environment(&self, target: &Target, options: &Options) -> Result<Vec<EnvChange>>;

    fn validate(&self, target: &Target, options: &Options) -> AuthResult<Identity>;

    fn sign_in(&self, target: &Target, options: &Options) -> Result<()>;

    /// Refreshes credentials that SDKs use separately from the CLI.
    fn prepare_sdk_credentials(
        &self,
        _target: &Target,
        _force: bool,
        _options: &Options,
    ) -> Result<()> {
        Ok(())
    }

    fn owns_registry(&self, host: &str) -> bool;

    /// Expands a user-supplied account, name, or region to a registry host.
    fn expand_registry(&self, target: &Target, value: &str) -> Result<String>;

    fn default_registries(
        &self,
        target: &Target,
        identity: &Identity,
        options: &Options,
    ) -> Result<Vec<String>>;

    fn registry_credential(
        &self,
        target: &Target,
        registry: &str,
        options: &Options,
    ) -> Result<Credential>;

    /// Docker credential helpers that replace a token login.
    fn registry_helpers(&self) -> &'static [&'static str] {
        &[]
    }

    fn doctor_checks(&self, target: Option<&Target>) -> Vec<DoctorCheck>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Availability {
    Enabled,
    Excluded,
    MissingCli { requested: bool },
}

pub struct Providers {
    requested: Option<Vec<Provider>>,
}

impl Providers {
    pub fn from_env() -> Result<Self> {
        let names = env_list("CLOUD_LOGIN_PROVIDERS");
        let requested = names
            .iter()
            .map(|name| {
                Provider::parse(&name.to_ascii_lowercase()).ok_or_else(|| {
                    format!(
                        "CLOUD_LOGIN_PROVIDERS has unknown provider '{name}'; use aws, azure, or gcp"
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            requested: (!requested.is_empty()).then_some(requested),
        })
    }

    pub fn availability(&self, provider: Provider) -> Availability {
        let requested = self
            .requested
            .as_ref()
            .map(|requested| requested.contains(&provider));
        if requested == Some(false) {
            Availability::Excluded
        } else if command_exists(provider.cli()) {
            Availability::Enabled
        } else {
            Availability::MissingCli {
                requested: requested.is_some(),
            }
        }
    }

    pub fn is_enabled(&self, provider: Provider) -> bool {
        self.availability(provider) == Availability::Enabled
    }

    pub fn enabled(&self) -> Vec<Provider> {
        Provider::ALL
            .into_iter()
            .filter(|provider| self.is_enabled(*provider))
            .collect()
    }

    pub fn require(&self, provider: Provider) -> Result<()> {
        match self.availability(provider) {
            Availability::Enabled => Ok(()),
            Availability::Excluded => Err(format!(
                "{} is disabled by CLOUD_LOGIN_PROVIDERS",
                provider.label()
            )),
            Availability::MissingCli { .. } => Err(format!(
                "{} CLI (`{}`) was not found in PATH",
                provider.label(),
                provider.cli()
            )),
        }
    }

    pub fn require_any(&self) -> Result<Vec<Provider>> {
        let enabled = self.enabled();
        if enabled.is_empty() {
            Err(match &self.requested {
                None => "no cloud CLI was found in PATH; install `aws`, `az`, or `gcloud`".into(),
                Some(requested) => format!(
                    "no CLI for the providers in CLOUD_LOGIN_PROVIDERS was found in PATH; install {}",
                    join_commands(requested, Provider::cli)
                ),
            })
        } else {
            Ok(enabled)
        }
    }
}

pub fn join_commands(providers: &[Provider], command: fn(Provider) -> &'static str) -> String {
    providers
        .iter()
        .map(|provider| format!("`{}`", command(*provider)))
        .collect::<Vec<_>>()
        .join(" or ")
}

/// Parses `[section]` headers in AWS and gcloud configuration files.
fn parse_section(line: &str) -> Option<&str> {
    line.trim()
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .map(str::trim)
}

/// Returns the non-empty `key = value` pairs of one INI section.
fn section_properties<'a>(contents: &'a str, section: &str) -> Vec<(&'a str, &'a str)> {
    let mut inside = false;
    let mut properties = Vec::new();
    for line in contents.lines() {
        if let Some(name) = parse_section(line) {
            inside = name == section;
        } else if inside {
            properties.extend(parse_property(line));
        }
    }
    properties
}

fn parse_property(line: &str) -> Option<(&str, &str)> {
    line.split_once('=')
        .map(|(key, value)| (key.trim(), value.trim()))
        .filter(|(key, value)| !value.is_empty() && !key.starts_with(['#', ';']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_selections_only_on_known_providers() {
        let selection = Selection::parse("aws:team:dev").unwrap();
        assert_eq!(selection.id, "team:dev");
        assert_eq!(selection.to_string(), "aws:team:dev");
        assert_eq!(Selection::parse("team:dev"), None);
        assert_eq!(Selection::parse("aws:"), None);
    }

    #[test]
    fn shortens_identities_for_display() {
        for (principal, expected) in [
            (
                "arn:aws:sts::1:assumed-role/Developer/drew",
                "Developer/drew",
            ),
            ("arn:aws:iam::1:user/drew", "drew"),
            ("drew@example.com", "drew@example.com"),
        ] {
            let identity = Identity {
                principal: principal.into(),
                ..Identity::default()
            };
            assert_eq!(identity.display_name(), expected);
        }
    }

    #[test]
    fn reads_properties_from_one_section() {
        let contents =
            "[core]\nproject = demo\n# account = old\nempty =\n[compute]\nregion=us-east1\n";
        assert_eq!(section_properties(contents, "core"), [("project", "demo")]);
    }
}
