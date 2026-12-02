use super::{
    AuthError, AuthResult, CloudProvider, Credential, Identity, Provider, SignIn, Target,
    parse_section, section_properties,
};
use crate::process::{
    EnvChange, Invocation, command_error, contains_any, env_path, env_text, home_dir,
    output_detail, read_optional, stdout_text,
};
use crate::report::DoctorCheck;
use crate::{Options, Result};
use std::collections::BTreeSet;
use std::env;
use std::path::PathBuf;
use std::process::Output;

const STATIC_CREDENTIALS: [&str; 4] = [
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
];

pub struct Aws;

impl CloudProvider for Aws {
    fn discover(&self) -> Result<Vec<Target>> {
        let config = read_optional(&config_path())?;
        let mut profiles = parse_profiles(&config);
        profiles.extend(parse_profiles(&read_optional(&credentials_path())?));
        profiles.extend(profiles_from_cli());
        Ok(profiles
            .iter()
            .map(|profile| parse_target(&config, profile))
            .collect())
    }

    fn restore(&self, id: &str) -> Result<Option<Target>> {
        Ok(Some(parse_target(&read_optional(&config_path())?, id)))
    }

    fn shell_target_id(&self) -> Option<String> {
        env_text("AWS_PROFILE")
    }

    fn cli_environment(&self, target: &Target) -> Result<Vec<EnvChange>> {
        let mut changes = profile_environment(target);
        changes.push(EnvChange::Set("AWS_PAGER", String::new()));
        Ok(changes)
    }

    fn shell_environment(&self, target: &Target, _options: &Options) -> Result<Vec<EnvChange>> {
        Ok(profile_environment(target))
    }

    fn validate(&self, target: &Target, options: &Options) -> AuthResult<Identity> {
        let args = ["sts", "get-caller-identity", "--output", "json"];
        let output = self.invocation(target, &args)?.capture(options)?;
        if output.status.success() {
            Ok(parse_identity(&output.stdout)?)
        } else {
            Err(aws_error(
                "AWS credential check failed",
                target,
                &output,
                options.verbose,
            ))
        }
    }

    fn sign_in(&self, target: &Target, options: &Options) -> Result<()> {
        let args = sign_in_args(target)?;
        self.invocation(target, args)?.interact(options)
    }

    fn owns_registry(&self, host: &str) -> bool {
        host.contains(".dkr.ecr.")
    }

    fn expand_registry(&self, target: &Target, value: &str) -> Result<String> {
        if value.chars().all(|character| character.is_ascii_digit()) {
            Ok(ecr_registry(value, require_region(target)?))
        } else {
            Ok(value.to_string())
        }
    }

    fn default_registries(
        &self,
        target: &Target,
        identity: &Identity,
        _options: &Options,
    ) -> Result<Vec<String>> {
        match &target.region {
            None => Ok(Vec::new()),
            Some(_) if identity.account.is_empty() => {
                Err("AWS returned no account ID; skipped ECR login".into())
            }
            Some(region) => Ok(vec![ecr_registry(&identity.account, region)]),
        }
    }

    fn registry_credential(
        &self,
        target: &Target,
        registry: &str,
        options: &Options,
    ) -> Result<Credential> {
        let region = ecr_region(registry).map_or_else(|| require_region(target), Ok)?;
        let args = ["ecr", "get-login-password", "--region", region];
        let output = self.invocation(target, &args)?.capture(options)?;
        if output.status.success() {
            Ok(Credential {
                username: "AWS",
                password: output.stdout,
            })
        } else {
            let context = "could not get an ECR login token";
            Err(aws_error(context, target, &output, options.verbose).into())
        }
    }

    fn registry_helpers(&self) -> &'static [&'static str] {
        &["ecr-login"]
    }

    fn doctor_checks(&self, target: Option<&Target>) -> Vec<DoctorCheck> {
        let path = config_path();
        let mut checks = vec![
            DoctorCheck::pass_or_warn(path.is_file(), "AWS config", path.display()),
            environment_check(),
        ];
        checks.extend(target.map(|target| DoctorCheck::region(target.region.as_deref())));
        checks
    }
}

impl Aws {
    fn invocation<'a>(&self, target: &'a Target, args: &[&'a str]) -> Result<Invocation<'a>> {
        Ok(Invocation {
            program: "aws",
            args: [args, &["--profile", &target.id]].concat(),
            environment: self.cli_environment(target)?,
        })
    }
}

fn sign_in_args(target: &Target) -> Result<&'static [&'static str]> {
    match target.sign_in {
        SignIn::AwsSso => Ok(&["sso", "login"]),
        SignIn::AwsLogin => Ok(&["login"]),
        _ => Err(format!(
            "profile '{}' is not configured for SSO or `aws login`; refresh its credentials manually",
            target.name
        )),
    }
}

fn profile_environment(target: &Target) -> Vec<EnvChange> {
    let mut changes = vec![
        EnvChange::Set("AWS_PROFILE", target.id.clone()),
        EnvChange::Set("AWS_DEFAULT_PROFILE", target.id.clone()),
    ];
    changes.extend(STATIC_CREDENTIALS.map(EnvChange::Unset));
    changes
}

fn environment_check() -> DoctorCheck {
    let overrides: Vec<&str> = STATIC_CREDENTIALS
        .into_iter()
        .filter(|name| env::var_os(name).is_some())
        .collect();
    let detail = if overrides.is_empty() {
        "no static credential overrides".to_string()
    } else {
        format!(
            "{} override profiles; switching with the shell hook clears them",
            overrides.join(", ")
        )
    };
    DoctorCheck::pass_or_warn(overrides.is_empty(), "AWS environment", detail)
}

fn config_path() -> PathBuf {
    env_path("AWS_CONFIG_FILE")
        .unwrap_or_else(|| home_dir().unwrap_or_default().join(".aws/config"))
}

fn credentials_path() -> PathBuf {
    env_path("AWS_SHARED_CREDENTIALS_FILE")
        .unwrap_or_else(|| home_dir().unwrap_or_default().join(".aws/credentials"))
}

fn profiles_from_cli() -> BTreeSet<String> {
    let invocation = Invocation {
        program: "aws",
        args: vec!["configure", "list-profiles"],
        environment: Vec::new(),
    };
    invocation
        .capture(&Options::default())
        .ok()
        .filter(|output| output.status.success())
        .map(|output| stdout_text(&output))
        .unwrap_or_default()
        .lines()
        .map(|profile| profile.trim().to_string())
        .filter(|profile| !profile.is_empty())
        .collect()
}

fn parse_profiles(contents: &str) -> BTreeSet<String> {
    contents
        .lines()
        .filter_map(parse_section)
        .filter_map(profile_name)
        .map(str::to_string)
        .collect()
}

fn profile_name(section: &str) -> Option<&str> {
    match section.strip_prefix("profile ") {
        Some(profile) => Some(profile.trim()),
        None => (!section.contains(' ')).then_some(section),
    }
}

fn parse_target(contents: &str, profile: &str) -> Target {
    let section = if profile == "default" {
        "default".to_string()
    } else {
        format!("profile {profile}")
    };
    let mut target = Target::new(Provider::Aws, profile);
    for (key, value) in section_properties(contents, &section) {
        apply_property(&mut target, key, value);
    }
    target
}

fn apply_property(target: &mut Target, key: &str, value: &str) {
    match key {
        "region" => target.region = Some(value.to_string()),
        "sso_account_id" => target.account = Some(value.to_string()),
        _ => apply_auth_property(target, key, value),
    }
}

fn apply_auth_property(target: &mut Target, key: &str, value: &str) {
    match key {
        "sso_session" | "sso_start_url" => set_sign_in(target, SignIn::AwsSso, "SSO"),
        "login_session" if target.sign_in != SignIn::AwsSso => {
            set_sign_in(target, SignIn::AwsLogin, "login");
        }
        _ => apply_role_property(target, key, value),
    }
}

fn set_sign_in(target: &mut Target, sign_in: SignIn, auth: &'static str) {
    target.sign_in = sign_in;
    target.auth = auth;
}

fn apply_role_property(target: &mut Target, key: &str, value: &str) {
    if !matches!(key, "role_arn" | "source_profile") {
        return;
    }
    if target.sign_in == SignIn::Manual {
        target.auth = "role";
    }
    if let Some(account) = value.split(':').nth(4).filter(|_| key == "role_arn") {
        target.account = Some(account.to_string());
    }
}

fn parse_identity(bytes: &[u8]) -> Result<Identity> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("AWS returned invalid identity JSON: {error}"))?;
    Ok(Identity {
        account: value["Account"].as_str().unwrap_or_default().to_string(),
        principal: value["Arn"].as_str().unwrap_or_default().to_string(),
    })
}

fn require_region(target: &Target) -> Result<&str> {
    target
        .region
        .as_deref()
        .ok_or_else(|| format!("profile '{}' has no region; skipped ECR login", target.name))
}

fn ecr_region(registry: &str) -> Option<&str> {
    registry.split_once(".dkr.ecr.")?.1.split('.').next()
}

fn ecr_dns_suffix(region: &str) -> &'static str {
    const SUFFIXES: [(&str, &str); 6] = [
        ("cn-", "amazonaws.com.cn"),
        ("us-iso-", "c2s.ic.gov"),
        ("us-isob-", "sc2s.sgov.gov"),
        ("eu-isoe-", "cloud.adc-e.uk"),
        ("us-isof-", "csp.hci.ic.gov"),
        ("eusc-", "amazonaws.eu"),
    ];
    SUFFIXES
        .into_iter()
        .find_map(|(prefix, suffix)| region.starts_with(prefix).then_some(suffix))
        .unwrap_or("amazonaws.com")
}

fn ecr_registry(account: &str, region: &str) -> String {
    format!("{account}.dkr.ecr.{region}.{}", ecr_dns_suffix(region))
}

struct ErrorRule {
    patterns: &'static [&'static str],
    sign_in: bool,
    message: fn(&Target) -> String,
}

const ERROR_RULES: [ErrorRule; 6] = [
    ErrorRule {
        patterns: &[
            "expiredtoken",
            "token has expired",
            "unauthorizedssotoken",
            "sso session associated with this profile has expired",
            "error loading sso token",
            "session has expired",
        ],
        sign_in: true,
        message: |target| {
            format!(
                "credentials for '{}' expired; run `{}`",
                target.name,
                target.login_command()
            )
        },
    },
    ErrorRule {
        patterns: &[
            "unable to locate credentials",
            "invalidclienttokenid",
            "unrecognizedclientexception",
            "credentials could not be loaded",
        ],
        sign_in: true,
        message: |target| {
            format!(
                "credentials for '{}' are unavailable; run `{}`",
                target.name,
                target.login_command()
            )
        },
    },
    ErrorRule {
        patterns: &["accessdenied", "access denied", "not authorized"],
        sign_in: false,
        message: |target| {
            format!(
                "access denied for '{}'; verify its IAM permissions",
                target.name
            )
        },
    },
    ErrorRule {
        patterns: &[
            "could not connect",
            "endpoint url",
            "timed out",
            "name or service not known",
            "temporary failure in name resolution",
        ],
        sign_in: false,
        message: |_| {
            "could not reach AWS; check the network, proxy, and configured region".to_string()
        },
    },
    ErrorRule {
        patterns: &["you must specify a region", "invalid region"],
        sign_in: false,
        message: |target| {
            format!(
                "profile '{0}' has no valid region; configure one with `aws configure set region <region> --profile {0}`",
                target.name
            )
        },
    },
    ErrorRule {
        patterns: &["config profile"],
        sign_in: false,
        message: |target| {
            format!(
                "profile '{}' is missing from the AWS configuration",
                target.name
            )
        },
    },
];

fn aws_error(context: &str, target: &Target, output: &Output, verbose: bool) -> AuthError {
    let detail = output_detail(output);
    let normalized = detail.to_ascii_lowercase();
    let Some(rule) = ERROR_RULES
        .iter()
        .find(|rule| contains_any(&normalized, rule.patterns))
    else {
        return AuthError::Other(command_error(context, output));
    };
    let mut message = format!("{context}: {}", (rule.message)(target));
    if verbose {
        message.push_str(&format!("\nAWS CLI: {detail}"));
    }
    if rule.sign_in {
        AuthError::SignInRequired(message)
    } else {
        AuthError::Other(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_profiles_from_config_and_credentials() {
        let contents =
            "[default]\n[profile dev]\n[sso-session company]\n[services local]\n[legacy]\n";
        let profiles: Vec<_> = parse_profiles(contents).into_iter().collect();
        assert_eq!(profiles, ["default", "dev", "legacy"]);
    }

    #[test]
    fn reads_region_account_and_sign_in_method() {
        let contents = r#"
            [default]
            login_session = browser
            region = us-west-2
            [profile dev]
            region = eu-west-1
            sso_session = company
            sso_account_id = 111122223333
            [profile admin]
            source_profile = dev
            role_arn = arn:aws:iam::444455556666:role/team/Admin
            [profile keys]
        "#;
        let cases = [
            (
                "default",
                SignIn::AwsLogin,
                "login",
                Some("us-west-2"),
                None,
            ),
            (
                "dev",
                SignIn::AwsSso,
                "SSO",
                Some("eu-west-1"),
                Some("111122223333"),
            ),
            ("admin", SignIn::Manual, "role", None, Some("444455556666")),
            ("keys", SignIn::Manual, "credentials", None, None),
        ];
        for (profile, sign_in, auth, region, account) in cases {
            let target = parse_target(contents, profile);
            assert_eq!(target.sign_in, sign_in, "{profile}");
            assert_eq!(target.auth, auth, "{profile}");
            assert_eq!(target.region.as_deref(), region, "{profile}");
            assert_eq!(target.account.as_deref(), account, "{profile}");
        }
    }

    #[test]
    fn builds_ecr_registries_for_all_aws_partitions() {
        for (region, suffix) in [
            ("us-east-1", "amazonaws.com"),
            ("cn-north-1", "amazonaws.com.cn"),
            ("us-gov-west-1", "amazonaws.com"),
            ("us-iso-east-1", "c2s.ic.gov"),
            ("us-isob-east-1", "sc2s.sgov.gov"),
            ("eu-isoe-west-1", "cloud.adc-e.uk"),
            ("us-isof-south-1", "csp.hci.ic.gov"),
            ("eusc-de-east-1", "amazonaws.eu"),
        ] {
            let registry = ecr_registry("123456789012", region);
            assert_eq!(registry, format!("123456789012.dkr.ecr.{region}.{suffix}"));
            assert_eq!(ecr_region(&registry), Some(region));
        }
    }

    #[cfg(unix)]
    #[test]
    fn decides_which_failures_sign_in_can_fix() {
        use std::os::unix::process::ExitStatusExt;
        let target = Target::new(Provider::Aws, "dev");
        for (detail, sign_in, expected) in [
            (
                "ExpiredToken: token has expired",
                true,
                "cloud-login login aws:dev",
            ),
            ("Unable to locate credentials", true, "unavailable"),
            ("AccessDenied: not authorized", false, "IAM permissions"),
            (
                "Could not connect to the endpoint URL",
                false,
                "check the network",
            ),
            ("You must specify a region", false, "no valid region"),
            (
                "The config profile (dev) could not be found",
                false,
                "missing",
            ),
            ("something else", false, "something else"),
        ] {
            let output = Output {
                status: std::process::ExitStatus::from_raw(256),
                stdout: Vec::new(),
                stderr: detail.into(),
            };
            let error = aws_error("check", &target, &output, true);
            assert_eq!(
                matches!(error, AuthError::SignInRequired(_)),
                sign_in,
                "{detail}"
            );
            assert!(String::from(error).contains(expected), "{detail}");
        }
    }
}
