use super::{AuthError, AuthResult, CloudProvider, Credential, Identity, Provider, SignIn, Target};
use crate::process::{
    EnvChange, Invocation, command_error, contains_any, create_private_dir, env_path, home_dir,
    output_detail, read_optional, stdout_text,
};
use crate::report::DoctorCheck;
use crate::state::{is_managed, state_dir};
use crate::{Options, Result};
use serde_json::Value;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

const TOKEN_USERNAME: &str = "00000000-0000-0000-0000-000000000000";
const BASE_DIR_VARIABLE: &str = "CLOUD_LOGIN_AZURE_BASE_DIR";
const REGISTRY_SUFFIXES: [(&str, &str); 3] = [
    ("AzureCloud", ".azurecr.io"),
    ("AzureUSGovernment", ".azurecr.us"),
    ("AzureChinaCloud", ".azurecr.cn"),
];

pub struct Azure;

impl CloudProvider for Azure {
    fn discover(&self) -> Result<Vec<Target>> {
        let mut targets: Vec<Target> = Vec::new();
        for directory in profile_directories()? {
            add_unknown(&mut targets, read_subscriptions(&directory)?);
        }
        targets.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(name_duplicates_by_id(targets))
    }

    fn shell_target_id(&self) -> Option<String> {
        env_path("AZURE_CONFIG_DIR")
            .filter(|path| is_managed(path))
            .and_then(|path| Some(path.file_name()?.to_str()?.to_string()))
    }

    fn cli_environment(&self, target: &Target) -> Result<Vec<EnvChange>> {
        let directory = subscription_directory(target)?;
        let mut changes = vec![EnvChange::Set(
            "AZURE_CONFIG_DIR",
            directory.display().to_string(),
        )];
        // Extensions live under AZURE_CONFIG_DIR by default, so an isolated
        // directory would hide the ones that are already installed.
        if env_path("AZURE_EXTENSION_DIR").is_none() {
            let extensions = base_directory().join("cliextensions");
            changes.push(EnvChange::Set(
                "AZURE_EXTENSION_DIR",
                extensions.display().to_string(),
            ));
        }
        Ok(changes)
    }

    fn shell_environment(&self, target: &Target, _options: &Options) -> Result<Vec<EnvChange>> {
        let mut changes = self.cli_environment(target)?;
        changes.extend([
            EnvChange::Set(BASE_DIR_VARIABLE, base_directory().display().to_string()),
            EnvChange::Set("ARM_SUBSCRIPTION_ID", target.id.clone()),
            set_or_unset("ARM_TENANT_ID", target.tenant.as_ref()),
        ]);
        Ok(changes)
    }

    fn validate(&self, target: &Target, options: &Options) -> AuthResult<Identity> {
        require_profile(target)?;
        let args = [
            "account",
            "get-access-token",
            "--subscription",
            &target.id,
            "--query",
            "expiresOn",
            "--output",
            "tsv",
        ];
        let output = self.invocation(target, &args)?.capture(options)?;
        if output.status.success() {
            signed_in_identity(target).map_err(AuthError::from)
        } else {
            Err(azure_error(target, &output, options.verbose))
        }
    }

    fn sign_in(&self, target: &Target, options: &Options) -> Result<()> {
        require_user(target)?;
        create_private_dir(&subscription_directory(target)?)?;
        sign_in_commands(target)
            .iter()
            .try_for_each(|args| self.run_sign_in(target, args, options))
    }

    fn owns_registry(&self, host: &str) -> bool {
        REGISTRY_SUFFIXES
            .iter()
            .any(|(_, suffix)| host.ends_with(suffix))
    }

    fn expand_registry(&self, target: &Target, value: &str) -> Result<String> {
        if self.owns_registry(value) {
            Ok(value.to_string())
        } else if value.contains('.') {
            Err(format!("'{value}' is not an Azure Container Registry host"))
        } else {
            Ok(format!("{value}{}", registry_suffix(target)))
        }
    }

    fn default_registries(
        &self,
        target: &Target,
        _identity: &Identity,
        options: &Options,
    ) -> Result<Vec<String>> {
        let args = [
            "acr",
            "list",
            "--subscription",
            &target.id,
            "--query",
            "[].loginServer",
            "--output",
            "tsv",
        ];
        let output = self.invocation(target, &args)?.capture(options)?;
        if output.status.success() {
            Ok(stdout_text(&output).lines().map(str::to_string).collect())
        } else {
            Err(command_error("could not list Azure registries", &output))
        }
    }

    fn registry_credential(
        &self,
        target: &Target,
        registry: &str,
        options: &Options,
    ) -> Result<Credential> {
        let name = registry.split('.').next().unwrap_or(registry);
        let args = [
            "acr",
            "login",
            "--subscription",
            &target.id,
            "--name",
            name,
            "--expose-token",
            "--query",
            "accessToken",
            "--output",
            "tsv",
        ];
        let output = self.invocation(target, &args)?.capture(options)?;
        if output.status.success() {
            Ok(Credential {
                username: TOKEN_USERNAME,
                password: stdout_text(&output).into_bytes(),
            })
        } else {
            let context = format!("could not get a token for {registry}");
            Err(command_error(&context, &output))
        }
    }

    fn doctor_checks(&self, _target: Option<&Target>) -> Vec<DoctorCheck> {
        let overrides: Vec<&str> = ["ARM_CLIENT_ID", "ARM_CLIENT_SECRET", "AZURE_CLIENT_SECRET"]
            .into_iter()
            .filter(|name| env::var_os(name).is_some())
            .collect();
        let detail = if overrides.is_empty() {
            "no service principal overrides".to_string()
        } else {
            format!(
                "{} can override the sign-in in Terraform and SDKs",
                overrides.join(", ")
            )
        };
        vec![DoctorCheck::pass_or_warn(
            overrides.is_empty(),
            "Azure environment",
            detail,
        )]
    }
}

impl Azure {
    fn run_sign_in(&self, target: &Target, args: &[&str], options: &Options) -> Result<()> {
        let mut invocation = self.invocation(target, args)?;
        // The subscription prompt is redundant: `az account set` runs next.
        invocation.environment.push(EnvChange::Set(
            "AZURE_CORE_LOGIN_EXPERIENCE_V2",
            "off".into(),
        ));
        invocation.interact(options)
    }

    fn invocation<'a>(&self, target: &Target, args: &[&'a str]) -> Result<Invocation<'a>> {
        Ok(Invocation {
            program: "az",
            args: args.to_vec(),
            environment: self.cli_environment(target)?,
        })
    }
}

fn add_unknown(targets: &mut Vec<Target>, found: Vec<Target>) {
    for target in found {
        if !targets.iter().any(|known| known.id == target.id) {
            targets.push(target);
        }
    }
}

fn set_or_unset(name: &'static str, value: Option<&String>) -> EnvChange {
    match value {
        Some(value) => EnvChange::Set(name, value.clone()),
        None => EnvChange::Unset(name),
    }
}

fn sign_in_commands(target: &Target) -> Vec<Vec<&str>> {
    let mut login = vec!["login", "--output", "none"];
    if let Some(tenant) = &target.tenant {
        login.extend(["--tenant", tenant]);
    }
    let select = vec!["account", "set", "--subscription", &target.id];
    match target.environment.as_deref() {
        None | Some("AzureCloud") => vec![login, select],
        Some(cloud) => vec![vec!["cloud", "set", "--name", cloud], login, select],
    }
}

fn registry_suffix(target: &Target) -> &'static str {
    REGISTRY_SUFFIXES
        .into_iter()
        .find(|(cloud, _)| target.environment.as_deref() == Some(cloud))
        .map_or(".azurecr.io", |(_, suffix)| suffix)
}

fn base_directory() -> PathBuf {
    env_path("AZURE_CONFIG_DIR")
        .filter(|path| !is_managed(path))
        .or_else(|| env_path(BASE_DIR_VARIABLE))
        .unwrap_or_else(|| home_dir().unwrap_or_default().join(".azure"))
}

fn managed_root() -> Result<PathBuf> {
    Ok(state_dir()?.join("azure"))
}

fn subscription_directory(target: &Target) -> Result<PathBuf> {
    Ok(managed_root()?.join(&target.id))
}

fn profile_directories() -> Result<Vec<PathBuf>> {
    let mut directories = vec![base_directory()];
    if let Ok(entries) = fs::read_dir(managed_root()?) {
        directories.extend(entries.flatten().map(|entry| entry.path()));
    }
    Ok(directories)
}

fn read_subscriptions(directory: &Path) -> Result<Vec<Target>> {
    let path = directory.join("azureProfile.json");
    parse_subscriptions(&read_optional(&path)?)
        .map_err(|error| format!("could not parse {}: {error}", path.display()))
}

fn parse_subscriptions(contents: &str) -> serde_json::Result<Vec<Target>> {
    let contents = contents.trim_start_matches('\u{feff}').trim();
    if contents.is_empty() {
        return Ok(Vec::new());
    }
    let profile: Value = serde_json::from_str(contents)?;
    Ok(profile["subscriptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_subscription)
        .collect())
}

fn parse_subscription(value: &Value) -> Option<Target> {
    let text = |key: &str| value[key].as_str().map(str::to_string);
    let id = text("id").filter(|id| is_safe_directory_name(id))?;
    let name = text("name").filter(|name| name != "N/A(tenant level account)")?;
    let is_user = value["user"]["type"].as_str() == Some("user");
    Some(Target {
        name,
        account: Some(id.clone()),
        principal: value["user"]["name"].as_str().map(str::to_string),
        tenant: text("tenantId"),
        environment: text("environmentName"),
        auth: if is_user { "user" } else { "service" },
        sign_in: if is_user {
            SignIn::Browser
        } else {
            SignIn::Manual
        },
        ..Target::new(Provider::Azure, &id)
    })
}

fn is_safe_directory_name(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

fn name_duplicates_by_id(targets: Vec<Target>) -> Vec<Target> {
    let names: Vec<String> = targets.iter().map(|target| target.name.clone()).collect();
    targets
        .into_iter()
        .map(|mut target| {
            if names.iter().filter(|name| **name == target.name).count() > 1 {
                target.name = format!("{} ({})", target.name, target.id);
            }
            target
        })
        .collect()
}

fn signed_in_identity(target: &Target) -> Result<Identity> {
    let principal = read_subscriptions(&subscription_directory(target)?)?
        .into_iter()
        .find(|known| known.id == target.id)
        .and_then(|known| known.principal)
        .or_else(|| target.principal.clone());
    Ok(Identity {
        account: target.id.clone(),
        principal: principal.unwrap_or_default(),
    })
}

fn require_profile(target: &Target) -> AuthResult<()> {
    let profile = subscription_directory(target)?.join("azureProfile.json");
    if profile.is_file() {
        Ok(())
    } else {
        Err(sign_in_required(target))
    }
}

fn require_user(target: &Target) -> Result<()> {
    if target.sign_in == SignIn::Manual {
        return Err(format!(
            "subscription '{}' uses a service principal or managed identity; run `az login` for it manually with AZURE_CONFIG_DIR={}",
            target.name,
            subscription_directory(target)?.display()
        ));
    }
    Ok(())
}

fn sign_in_required(target: &Target) -> AuthError {
    AuthError::SignInRequired(format!(
        "subscription '{}' needs sign-in; run `{}`",
        target.name,
        target.login_command()
    ))
}

fn azure_error(target: &Target, output: &Output, verbose: bool) -> AuthError {
    const NETWORK: [&str; 4] = [
        "failed to establish a new connection",
        "max retries exceeded",
        "connection aborted",
        "timed out",
    ];
    const SIGN_IN: [&str; 4] = [
        "az login",
        "aadsts",
        "check the spelling",
        "doesn't exist in cloud",
    ];
    let context = "Azure credential check failed";
    let detail = output_detail(output).to_ascii_lowercase();
    if verbose {
        eprintln!("Azure CLI: {}", output_detail(output));
    }
    if contains_any(&detail, &NETWORK) {
        AuthError::Other(format!(
            "{context}: could not reach Azure; check the network and proxy"
        ))
    } else if contains_any(&detail, &SIGN_IN) {
        sign_in_required(target)
    } else {
        AuthError::Other(command_error(context, output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subscription(id: &str, name: &str, kind: &str, cloud: &str) -> Value {
        serde_json::json!({
            "id": id, "name": name, "tenantId": "tenant-1", "environmentName": cloud,
            "user": {"name": "drew@example.com", "type": kind},
        })
    }

    #[test]
    fn parses_profile_with_byte_order_mark_and_skips_unusable_entries() {
        let profile = serde_json::json!({"subscriptions": [
            subscription("1111-a", "Pay As You Go", "user", "AzureCloud"),
            subscription("2222-b", "CI", "servicePrincipal", "AzureUSGovernment"),
            subscription("3333-c", "N/A(tenant level account)", "user", "AzureCloud"),
            subscription("../escape", "Bad", "user", "AzureCloud"),
        ]});
        let targets = parse_subscriptions(&format!("\u{feff}{profile}")).unwrap();
        let names: Vec<_> = targets.iter().map(|target| target.name.as_str()).collect();
        assert_eq!(names, ["Pay As You Go", "CI"]);
        assert_eq!(targets[0].sign_in, SignIn::Browser);
        assert_eq!(targets[1].sign_in, SignIn::Manual);
        assert_eq!(
            Azure.expand_registry(&targets[1], "images").unwrap(),
            "images.azurecr.us"
        );
        assert_eq!(
            sign_in_commands(&targets[1])[0],
            ["cloud", "set", "--name", "AzureUSGovernment"]
        );
        assert!(parse_subscriptions("not json").is_err());
        assert!(parse_subscriptions("").unwrap().is_empty());
    }

    #[test]
    fn adds_the_id_when_subscriptions_share_a_name() {
        let named = |id: &str, name: &str| Target {
            name: name.into(),
            ..Target::new(Provider::Azure, id)
        };
        let targets =
            name_duplicates_by_id(vec![named("1", "dev"), named("2", "dev"), named("3", "qa")]);
        let names: Vec<_> = targets.into_iter().map(|target| target.name).collect();
        assert_eq!(names, ["dev (1)", "dev (2)", "qa"]);
    }

    #[test]
    fn never_sends_azure_tokens_to_other_hosts() {
        let target = Target::new(Provider::Azure, "1");
        assert!(
            Azure
                .expand_registry(&target, "registry.example.com")
                .is_err()
        );
        assert_eq!(
            Azure.expand_registry(&target, "images.azurecr.io").unwrap(),
            "images.azurecr.io"
        );
    }
}
