use crate::color::Colorize;
use crate::process::{
    Invocation, command_error, command_exists, env_list, env_path, home_dir, output_detail,
    read_optional, require_command, stdout_text,
};
use crate::provider::{Credential, Identity, Provider, Target};
use crate::{Options, Result};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Output;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryClient {
    Docker,
    Helm,
}

impl RegistryClient {
    pub const ALL: [Self; 2] = [Self::Docker, Self::Helm];

    fn command(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Helm => "helm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Docker => "Docker",
            Self::Helm => "Helm",
        }
    }

    fn login_args<'a>(self, registry: &'a str, username: &'a str) -> Vec<&'a str> {
        let login: &[&str] = match self {
            Self::Docker => &["login"],
            Self::Helm => &["registry", "login"],
        };
        let credentials = [registry, "--username", username, "--password-stdin"];
        [login, &credentials].concat()
    }

    fn config_path(self) -> Option<PathBuf> {
        match self {
            Self::Docker => env_path("DOCKER_CONFIG")
                .or_else(|| home_dir().map(|home| home.join(".docker")))
                .map(|directory| directory.join("config.json")),
            Self::Helm => env_path("HELM_REGISTRY_CONFIG").or_else(config_path_from_helm),
        }
    }

    pub fn credential_helper(self, registry: &str) -> Result<Option<String>> {
        let Some(path) = self.config_path() else {
            return Ok(None);
        };
        parse_credential_helper(&read_optional(&path)?, registry)
            .map_err(|error| format!("could not parse {}: {error}", path.display()))
    }
}

pub fn installed_clients() -> Vec<RegistryClient> {
    RegistryClient::ALL
        .into_iter()
        .filter(|client| command_exists(client.command()))
        .collect()
}

pub fn login(target: &Target, identity: &Identity, options: &Options) -> Result<()> {
    let clients = installed_clients();
    if clients.is_empty() {
        return Err("Docker and Helm are not installed; skipped registry login".into());
    }
    let failures: Vec<String> = registries(target, identity, options)?
        .iter()
        .flat_map(|registry| login_clients(target, registry, &clients, options))
        .filter_map(Result::err)
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Rejects hosts that belong to another cloud, so one cloud's token never goes
/// to another cloud's registry.
pub fn reject_foreign_registries(provider: Provider, registries: &[String]) -> Result<()> {
    for registry in registries {
        let host = registry_host(registry);
        let owner = Provider::ALL
            .into_iter()
            .find(|owner| owner.cloud().owns_registry(host));
        if let Some(owner) = owner.filter(|owner| *owner != provider) {
            return Err(format!(
                "registry '{host}' belongs to {}, but the target is on {}",
                owner.label(),
                provider.label()
            ));
        }
    }
    Ok(())
}

pub fn registries(target: &Target, identity: &Identity, options: &Options) -> Result<Vec<String>> {
    let mut configured = options.registries.clone();
    if configured.is_empty() {
        configured = env_list(target.provider.registries_variable());
    }
    let cloud = target.provider.cloud();
    if configured.is_empty() {
        return cloud.default_registries(target, identity, options);
    }
    reject_foreign_registries(target.provider, &configured)?;
    let hosts = configured
        .iter()
        .map(|value| cloud.expand_registry(target, registry_host(value)))
        .collect::<Result<BTreeSet<_>>>()?;
    Ok(hosts.into_iter().collect())
}

fn registry_host(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .unwrap_or(value)
        .split('/')
        .next()
        .unwrap_or_default()
}

fn login_clients(
    target: &Target,
    registry: &str,
    clients: &[RegistryClient],
    options: &Options,
) -> Vec<Result<()>> {
    let mut results = Vec::new();
    let mut token_clients = Vec::new();
    for &client in clients {
        match provider_helper(target, client, registry) {
            Ok(Some(helper)) => results.push(
                validate_helper(target, &helper, registry, options)
                    .map(|()| print_login(client, registry, Some(&helper), options)),
            ),
            Ok(None) => token_clients.push(client),
            Err(error) => results.push(Err(error)),
        }
    }
    results.extend(login_with_token(target, registry, &token_clients, options));
    results
}

fn login_with_token(
    target: &Target,
    registry: &str,
    clients: &[RegistryClient],
    options: &Options,
) -> Vec<Result<()>> {
    if clients.is_empty() {
        return Vec::new();
    }
    options.progress(format!("Requesting credentials for {registry}…"));
    let cloud = target.provider.cloud();
    match cloud.registry_credential(target, registry, options) {
        Ok(credential) => clients
            .iter()
            .map(|client| {
                token_login(*client, registry, &credential, options)
                    .map(|()| print_login(*client, registry, None, options))
            })
            .collect(),
        Err(error) => vec![Err(error)],
    }
}

fn provider_helper(
    target: &Target,
    client: RegistryClient,
    registry: &str,
) -> Result<Option<String>> {
    let helpers = target.provider.cloud().registry_helpers();
    Ok(client
        .credential_helper(registry)?
        .filter(|helper| helpers.contains(&helper.as_str())))
}

fn print_login(client: RegistryClient, registry: &str, helper: Option<&str>, options: &Options) {
    if !options.is_silent() {
        let detail = helper
            .map(|helper| format!("  ({helper})"))
            .unwrap_or_default();
        eprintln!(
            "{} {:<7} {registry}{}",
            "✓".green(),
            client.label(),
            detail.dimmed()
        );
    }
}

fn token_login(
    client: RegistryClient,
    registry: &str,
    credential: &Credential,
    options: &Options,
) -> Result<()> {
    let invocation = client_invocation(client, client.login_args(registry, credential.username));
    let mut output = invocation.feed(&credential.password, options)?;
    if needs_keychain_cleanup(client, &output) {
        clear_helm_credential(registry, &output, options)?;
        output = invocation.feed(&credential.password, options)?;
    }
    require_success(
        &output,
        &format!("{} login to {registry} failed", client.command()),
    )
}

fn needs_keychain_cleanup(client: RegistryClient, output: &Output) -> bool {
    client == RegistryClient::Helm && is_duplicate_keychain_item(output)
}

fn client_invocation(client: RegistryClient, args: Vec<&str>) -> Invocation<'_> {
    Invocation {
        program: client.command(),
        args,
        environment: Vec::new(),
    }
}

fn require_success(output: &Output, context: &str) -> Result<()> {
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(context, output))
    }
}

/// macOS Keychain error -25299 is `errSecDuplicateItem`.
fn is_duplicate_keychain_item(output: &Output) -> bool {
    let detail = output_detail(output).to_ascii_lowercase();
    !output.status.success()
        && (detail.contains("-25299")
            || detail.contains("the specified item already exists in the keychain"))
}

fn clear_helm_credential(registry: &str, failure: &Output, options: &Options) -> Result<()> {
    let args = vec!["registry", "logout", registry];
    let output = client_invocation(RegistryClient::Helm, args).capture(options)?;
    require_success(&output, "automatic Keychain cleanup failed").map_err(|error| {
        let context = format!("helm login to {registry} failed");
        format!("{}; {error}", command_error(&context, failure))
    })
}

fn validate_helper(target: &Target, helper: &str, registry: &str, options: &Options) -> Result<()> {
    let program = format!("docker-credential-{helper}");
    require_command(&program)?;
    let environment = target.provider.cloud().shell_environment(target, options)?;
    let output = Invocation {
        program: &program,
        args: vec!["get"],
        environment,
    }
    .feed(format!("{registry}\n").as_bytes(), options)?;
    require_success(
        &output,
        &format!("{program} could not authenticate to {registry}"),
    )
}

fn parse_credential_helper(contents: &str, registry: &str) -> serde_json::Result<Option<String>> {
    if contents.trim().is_empty() {
        return Ok(None);
    }
    let config: Value = serde_json::from_str(contents)?;
    Ok(config["credHelpers"][registry]
        .as_str()
        .or_else(|| config["credsStore"].as_str())
        .filter(|helper| !helper.is_empty())
        .map(str::to_string))
}

fn config_path_from_helm() -> Option<PathBuf> {
    let output = client_invocation(RegistryClient::Helm, vec!["env"])
        .capture(&Options::default())
        .ok()?;
    parse_helm_config_path(&stdout_text(&output))
}

fn parse_helm_config_path(contents: &str) -> Option<PathBuf> {
    contents
        .lines()
        .find_map(|line| line.trim().strip_prefix("HELM_REGISTRY_CONFIG="))
        .map(|value| value.trim().trim_matches('"'))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_registry_urls() {
        for value in [
            "https://r.example.com/repo/",
            "r.example.com",
            " http://r.example.com ",
        ] {
            assert_eq!(registry_host(value), "r.example.com");
        }
    }

    #[test]
    fn selects_host_specific_or_global_helper() {
        let config = r#"{"credsStore":"osxkeychain","credHelpers":{"a.example.com":"ecr-login"}}"#;
        let helper = |registry| parse_credential_helper(config, registry).unwrap();
        assert_eq!(helper("a.example.com").as_deref(), Some("ecr-login"));
        assert_eq!(helper("b.example.com").as_deref(), Some("osxkeychain"));
        assert!(parse_credential_helper("not json", "a.example.com").is_err());
    }

    #[test]
    fn reads_registry_config_path_from_helm_env() {
        assert_eq!(
            parse_helm_config_path("HELM_BIN=\"helm\"\nHELM_REGISTRY_CONFIG=\"/c.json\"\n"),
            Some(PathBuf::from("/c.json"))
        );
        assert_eq!(parse_helm_config_path("HELM_REGISTRY_CONFIG=\"\"\n"), None);
    }

    #[test]
    fn rejects_registries_of_other_clouds() {
        let check = |provider, host: &str| reject_foreign_registries(provider, &[host.into()]);
        assert!(check(Provider::Aws, "images.azurecr.io").is_err());
        assert!(check(Provider::Azure, "https://us-docker.pkg.dev/demo").is_err());
        assert!(check(Provider::Gcp, "1.dkr.ecr.us-east-1.amazonaws.com").is_err());
        assert!(check(Provider::Aws, "registry.example.com").is_ok());
    }
}
