use super::{
    AuthError, AuthResult, CloudProvider, Credential, Identity, Provider, SignIn, Target,
    section_properties,
};
use crate::process::{
    EnvChange, Invocation, command_error, contains_any, create_private_dir, env_path, env_text,
    home_dir, output_detail, read_optional, stdout_text,
};
use crate::report::DoctorCheck;
use crate::state::{is_managed, state_dir};
use crate::{Options, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

const ADC_VARIABLE: &str = "GOOGLE_APPLICATION_CREDENTIALS";
/// Each of these overrides the matching value in the selected configuration.
const CONFIGURATION_OVERRIDES: [&str; 4] = [
    "CLOUDSDK_CORE_ACCOUNT",
    "CLOUDSDK_CORE_PROJECT",
    "CLOUDSDK_AUTH_ACCESS_TOKEN",
    "CLOUDSDK_AUTH_ACCESS_TOKEN_FILE",
];

pub struct Gcp;

impl CloudProvider for Gcp {
    fn discover(&self) -> Result<Vec<Target>> {
        let Ok(entries) = fs::read_dir(config_directory().join("configurations")) else {
            return Ok(Vec::new());
        };
        let mut targets = entries
            .flatten()
            .filter_map(|entry| read_configuration(&entry.path()).transpose())
            .collect::<Result<Vec<_>>>()?;
        targets.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(targets)
    }

    fn shell_target_id(&self) -> Option<String> {
        env_text("CLOUDSDK_ACTIVE_CONFIG_NAME")
    }

    fn cli_environment(&self, target: &Target) -> Result<Vec<EnvChange>> {
        Ok(configuration_environment(target))
    }

    fn shell_environment(&self, target: &Target, options: &Options) -> Result<Vec<EnvChange>> {
        let mut changes = configuration_environment(target);
        changes.push(match &target.account {
            Some(project) => EnvChange::Set("GOOGLE_CLOUD_PROJECT", project.clone()),
            None => EnvChange::Unset("GOOGLE_CLOUD_PROJECT"),
        });
        changes.extend(adc_environment(target, options)?);
        Ok(changes)
    }

    fn validate(&self, target: &Target, options: &Options) -> AuthResult<Identity> {
        let output = self
            .invocation(target, &["auth", "print-access-token"])
            .capture(options)?;
        if output.status.success() {
            Ok(Identity {
                account: target.account.clone().unwrap_or_default(),
                principal: target.principal.clone().unwrap_or_default(),
            })
        } else {
            let context = "Google Cloud credential check failed";
            Err(gcp_error(context, target, &output, options.verbose))
        }
    }

    fn sign_in(&self, target: &Target, options: &Options) -> Result<()> {
        if target.sign_in == SignIn::Manual {
            return Err(format!(
                "configuration '{}' uses a service account; refresh it with `gcloud auth activate-service-account`",
                target.name
            ));
        }
        let mut args = vec!["auth", "login", "--force"];
        args.extend(target.principal.as_deref());
        self.invocation(target, &args).interact(options)
    }

    fn prepare_sdk_credentials(
        &self,
        target: &Target,
        force: bool,
        options: &Options,
    ) -> Result<()> {
        if !uses_managed_adc(target, options) {
            return Ok(());
        }
        if !force {
            match validate_adc(target, options) {
                Err(AuthError::SignInRequired(_)) => {}
                result => return result.map_err(String::from),
            }
        }
        sign_in_adc(target, options)
    }

    fn owns_registry(&self, host: &str) -> bool {
        host == "gcr.io" || host.ends_with(".gcr.io") || host.ends_with("-docker.pkg.dev")
    }

    fn expand_registry(&self, _target: &Target, value: &str) -> Result<String> {
        if self.owns_registry(value) {
            Ok(value.to_string())
        } else if value.contains('.') {
            Err(format!("'{value}' is not a Google Cloud registry host"))
        } else {
            Ok(format!("{value}-docker.pkg.dev"))
        }
    }

    fn default_registries(
        &self,
        target: &Target,
        _identity: &Identity,
        _options: &Options,
    ) -> Result<Vec<String>> {
        Ok(target
            .region
            .iter()
            .map(|region| format!("{region}-docker.pkg.dev"))
            .collect())
    }

    fn registry_credential(
        &self,
        target: &Target,
        registry: &str,
        options: &Options,
    ) -> Result<Credential> {
        let output = self
            .invocation(target, &["auth", "print-access-token"])
            .capture(options)?;
        if output.status.success() {
            Ok(Credential {
                username: "oauth2accesstoken",
                password: stdout_text(&output).into_bytes(),
            })
        } else {
            let context = format!("could not get a token for {registry}");
            Err(command_error(&context, &output))
        }
    }

    fn registry_helpers(&self) -> &'static [&'static str] {
        &["gcloud", "gcr"]
    }

    fn doctor_checks(&self, target: Option<&Target>) -> Vec<DoctorCheck> {
        target
            .into_iter()
            .flat_map(|target| {
                [
                    DoctorCheck::region(target.region.as_deref()),
                    adc_check(target),
                ]
            })
            .collect()
    }
}

impl Gcp {
    fn invocation<'a>(&self, target: &Target, args: &[&'a str]) -> Invocation<'a> {
        Invocation {
            program: "gcloud",
            args: args.to_vec(),
            environment: configuration_environment(target),
        }
    }
}

fn configuration_environment(target: &Target) -> Vec<EnvChange> {
    let mut changes = vec![EnvChange::Set(
        "CLOUDSDK_ACTIVE_CONFIG_NAME",
        target.id.clone(),
    )];
    changes.extend(CONFIGURATION_OVERRIDES.map(EnvChange::Unset));
    changes
}

fn config_directory() -> PathBuf {
    env_path("CLOUDSDK_CONFIG")
        .unwrap_or_else(|| home_dir().unwrap_or_default().join(".config/gcloud"))
}

fn read_configuration(path: &Path) -> Result<Option<Target>> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("config_"));
    match name {
        Some(name) => Ok(Some(parse_configuration(name, &read_optional(path)?))),
        None => Ok(None),
    }
}

fn parse_configuration(name: &str, contents: &str) -> Target {
    let property = |section: &str, key: &str| {
        section_properties(contents, section)
            .into_iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
    };
    let principal = property("core", "account");
    let is_service = principal
        .as_deref()
        .is_some_and(|account| account.ends_with("gserviceaccount.com"));
    Target {
        region: property("artifacts", "location").or_else(|| property("compute", "region")),
        account: property("core", "project"),
        principal,
        auth: if is_service { "service" } else { "user" },
        sign_in: if is_service {
            SignIn::Manual
        } else {
            SignIn::Browser
        },
        ..Target::new(Provider::Gcp, name)
    }
}

fn adc_directory(target: &Target) -> Result<PathBuf> {
    Ok(state_dir()?.join("gcp").join(&target.id))
}

fn adc_path(target: &Target) -> Result<PathBuf> {
    Ok(adc_directory(target)?.join("application_default_credentials.json"))
}

fn uses_managed_adc(target: &Target, options: &Options) -> bool {
    target.sign_in == SignIn::Browser && !options.skips_adc()
}

fn adc_environment(target: &Target, options: &Options) -> Result<Option<EnvChange>> {
    let path = adc_path(target)?;
    if uses_managed_adc(target, options) && path.is_file() {
        return Ok(Some(EnvChange::Set(
            ADC_VARIABLE,
            path.display().to_string(),
        )));
    }
    let is_ours = env_path(ADC_VARIABLE).is_some_and(|path| is_managed(&path));
    Ok(is_ours.then_some(EnvChange::Unset(ADC_VARIABLE)))
}

fn validate_adc(target: &Target, options: &Options) -> AuthResult<()> {
    let path = adc_path(target)?;
    let context = "Application Default Credentials check failed";
    if !path.is_file() {
        return Err(AuthError::SignInRequired(format!("{context}: not set up")));
    }
    let mut invocation = Gcp.invocation(
        target,
        &["auth", "application-default", "print-access-token"],
    );
    invocation
        .environment
        .push(EnvChange::Set(ADC_VARIABLE, path.display().to_string()));
    let output = invocation.capture(options)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(gcp_error(context, target, &output, options.verbose))
    }
}

/// gcloud keeps one credentials file per config directory, so each
/// configuration signs in with its own directory. The selected configuration
/// does not exist there and must not be requested.
fn sign_in_adc(target: &Target, options: &Options) -> Result<()> {
    let directory = adc_directory(target)?;
    create_private_dir(&directory)?;
    options.notice(format!(
        "opening sign-in for Application Default Credentials for {}…",
        target.qualified_name()
    ));
    let mut environment = vec![
        EnvChange::Unset("CLOUDSDK_ACTIVE_CONFIG_NAME"),
        EnvChange::Unset(ADC_VARIABLE),
        EnvChange::Set("CLOUDSDK_CONFIG", directory.display().to_string()),
    ];
    environment.extend(CONFIGURATION_OVERRIDES.map(EnvChange::Unset));
    environment.extend(
        target
            .account
            .clone()
            .map(|project| EnvChange::Set("CLOUDSDK_CORE_PROJECT", project)),
    );
    Invocation {
        program: "gcloud",
        args: vec!["auth", "application-default", "login"],
        environment,
    }
    .interact(options)
}

fn adc_check(target: &Target) -> DoctorCheck {
    let name = "Google ADC";
    if target.sign_in == SignIn::Manual {
        return DoctorCheck::skip(name, "not managed for service accounts");
    }
    match adc_path(target) {
        Ok(path) if path.is_file() => DoctorCheck::pass(name, path.display()),
        _ => DoctorCheck::warn(
            name,
            format!("not set up; run `{}`", target.login_command()),
        ),
    }
}

fn gcp_error(context: &str, target: &Target, output: &Output, verbose: bool) -> AuthError {
    const NETWORK: [&str; 5] = [
        "unable to find the server",
        "failed to establish a new connection",
        "max retries exceeded",
        "name resolution",
        "timed out",
    ];
    const SIGN_IN: [&str; 6] = [
        "gcloud auth login",
        "application-default login",
        "reauthentication",
        "invalid_grant",
        "do not currently have an active account",
        "does not have any valid credentials",
    ];
    let detail = output_detail(output).to_ascii_lowercase();
    if verbose {
        eprintln!("gcloud: {}", output_detail(output));
    }
    if contains_any(&detail, &NETWORK) {
        AuthError::Other(format!(
            "{context}: could not reach Google Cloud; check the network and proxy"
        ))
    } else if contains_any(&detail, &SIGN_IN) {
        AuthError::SignInRequired(format!(
            "{context}: '{}' needs sign-in; run `{}`",
            target.name,
            target.login_command()
        ))
    } else {
        AuthError::Other(command_error(context, output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_gcloud_configurations() {
        let user = parse_configuration(
            "dev",
            "[core]\naccount = drew@example.com\nproject = demo\n[compute]\nregion = us-east1\n",
        );
        assert_eq!(user.account.as_deref(), Some("demo"));
        assert_eq!(user.region.as_deref(), Some("us-east1"));
        assert_eq!(user.sign_in, SignIn::Browser);

        let service = parse_configuration(
            "ci",
            "[core]\naccount = ci@demo.iam.gserviceaccount.com\n[artifacts]\nlocation = us\n",
        );
        assert_eq!(service.sign_in, SignIn::Manual);
        assert_eq!(service.region.as_deref(), Some("us"));
    }

    #[test]
    fn never_sends_google_tokens_to_other_hosts() {
        let target = Target::new(Provider::Gcp, "dev");
        assert!(
            Gcp.expand_registry(&target, "registry.example.com")
                .is_err()
        );
        assert_eq!(
            Gcp.expand_registry(&target, "us").unwrap(),
            "us-docker.pkg.dev"
        );
        assert_eq!(
            Gcp.expand_registry(&target, "eu.gcr.io").unwrap(),
            "eu.gcr.io"
        );
    }
}
