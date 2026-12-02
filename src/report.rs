use crate::cli::Options;
use crate::color::Colorize;
use crate::provider::{Availability, Identity, Provider, Providers, Target};
use crate::registry::{RegistryClient, installed_clients, registries};
use crate::shell;
use crate::state::state_path;
use crate::{Result, catalog};
use serde_json::{Value, json};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckLevel {
    Pass,
    Skip,
    Warn,
    Fail,
}

impl CheckLevel {
    fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Skip => "skip",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    fn symbol(self) -> String {
        match self {
            Self::Pass => "✓".green().to_string(),
            Self::Skip => "–".dimmed().to_string(),
            Self::Warn => "!".yellow().to_string(),
            Self::Fail => "✗".red().to_string(),
        }
    }
}

#[derive(Debug)]
pub struct DoctorCheck {
    level: CheckLevel,
    name: String,
    detail: String,
}

impl DoctorCheck {
    fn new(level: CheckLevel, name: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self {
            level,
            name: name.to_string(),
            detail: detail.to_string(),
        }
    }

    pub fn pass(name: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self::new(CheckLevel::Pass, name, detail)
    }

    pub fn skip(name: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self::new(CheckLevel::Skip, name, detail)
    }

    pub fn warn(name: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self::new(CheckLevel::Warn, name, detail)
    }

    fn fail(name: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self::new(CheckLevel::Fail, name, detail)
    }

    pub fn pass_or_warn(passed: bool, name: &str, detail: impl fmt::Display) -> Self {
        if passed {
            Self::pass(name, detail)
        } else {
            Self::warn(name, detail)
        }
    }

    pub fn region(region: Option<&str>) -> Self {
        Self::pass_or_warn(
            region.is_some(),
            "Region",
            region.unwrap_or("not configured; default registry login will be skipped"),
        )
    }
}

pub fn doctor(
    providers: &Providers,
    scope: &[Provider],
    targets: &[Target],
    options: &Options,
) -> Result<()> {
    let mut checks: Vec<DoctorCheck> = scope
        .iter()
        .flat_map(|provider| provider_checks(providers, *provider, targets, options))
        .collect();
    if let Err(error) = providers.require_any() {
        checks.push(DoctorCheck::fail("Providers", error));
    }
    checks.extend(general_checks()?);
    print_checks(&checks, options);
    let failures = checks
        .iter()
        .filter(|check| check.level == CheckLevel::Fail)
        .count();
    if failures == 0 {
        Ok(())
    } else {
        Err(format!("doctor found {failures} blocking problem(s)"))
    }
}

fn provider_checks(
    providers: &Providers,
    provider: Provider,
    targets: &[Target],
    options: &Options,
) -> Vec<DoctorCheck> {
    let name = format!("{} CLI", provider.label());
    match providers.availability(provider) {
        Availability::Enabled => {
            let mut checks = vec![DoctorCheck::pass(name, provider.cli())];
            checks.extend(enabled_checks(provider, targets, options));
            checks
        }
        Availability::Excluded => {
            vec![DoctorCheck::skip(name, "disabled by CLOUD_LOGIN_PROVIDERS")]
        }
        Availability::MissingCli { requested: false } => {
            vec![DoctorCheck::skip(name, "not installed (optional)")]
        }
        Availability::MissingCli { requested: true } => vec![DoctorCheck::fail(
            name,
            format!("`{}` was not found in PATH", provider.cli()),
        )],
    }
}

fn enabled_checks(provider: Provider, targets: &[Target], options: &Options) -> Vec<DoctorCheck> {
    let target = targets.iter().find(|target| target.provider == provider);
    let mut checks = vec![
        discovery_check(provider),
        match target {
            Some(target) => DoctorCheck::pass("Active target", target.qualified_name()),
            None => DoctorCheck::skip("Active target", "none selected"),
        },
    ];
    checks.extend(
        target
            .into_iter()
            .flat_map(|t| credential_checks(t, options)),
    );
    checks.extend(provider.cloud().doctor_checks(target));
    checks
}

fn discovery_check(provider: Provider) -> DoctorCheck {
    let name = format!("{} targets", provider.label());
    match provider.cloud().discover() {
        Ok(targets) if targets.is_empty() => DoctorCheck::skip(
            name,
            format!("none found; run `{}`", provider.setup_command()),
        ),
        Ok(targets) => DoctorCheck::pass(name, format!("{} discovered", targets.len())),
        Err(error) => DoctorCheck::fail(name, error),
    }
}

fn credential_checks(target: &Target, options: &Options) -> Vec<DoctorCheck> {
    match target.provider.cloud().validate(target, options) {
        Ok(identity) => {
            let detail = format!("{} · {}", identity.account, identity.display_name());
            let mut checks = vec![DoctorCheck::pass("Credentials", detail)];
            checks.extend(docker_helper_check(target, &identity, options));
            checks
        }
        Err(error) => vec![DoctorCheck::fail("Credentials", String::from(error))],
    }
}

fn docker_helper_check(
    target: &Target,
    identity: &Identity,
    options: &Options,
) -> Option<DoctorCheck> {
    if options.skips_registry() || !installed_clients().contains(&RegistryClient::Docker) {
        return None;
    }
    match registries(target, identity, options) {
        Ok(registries) => registries.first().map(|registry| helper_check(registry)),
        Err(error) => Some(DoctorCheck::warn("Docker helper", error)),
    }
}

fn helper_check(registry: &str) -> DoctorCheck {
    let name = "Docker helper";
    match RegistryClient::Docker.credential_helper(registry) {
        Ok(Some(helper)) => DoctorCheck::pass(name, format!("{helper} for {registry}")),
        Ok(None) => DoctorCheck::pass(name, "not configured; cloud-login will use docker login"),
        Err(error) => DoctorCheck::warn(name, error),
    }
}

fn general_checks() -> Result<[DoctorCheck; 3]> {
    let hook = shell::hook_active();
    let hook_detail = if hook {
        "active".to_string()
    } else {
        format!("not active; run {}", shell::setup_hint())
    };
    let clients = client_names();
    Ok([
        DoctorCheck::pass_or_warn(hook, "Shell hook", hook_detail),
        DoctorCheck::pass("State", state_path()?.display()),
        DoctorCheck::pass_or_warn(
            !clients.is_empty(),
            "Registry clients",
            clients_label(&clients),
        ),
    ])
}

fn print_checks(checks: &[DoctorCheck], options: &Options) {
    if options.json {
        let values = checks.iter().map(|check| {
            json!({"status": check.level.name(), "name": check.name, "detail": check.detail})
        });
        println!("{}", values.collect::<Value>());
    } else if !options.quiet {
        for check in checks {
            println!(
                "{} {:<20} {}",
                check.level.symbol(),
                check.name,
                check.detail
            );
        }
    }
}

fn client_names() -> Vec<&'static str> {
    installed_clients()
        .into_iter()
        .map(RegistryClient::label)
        .collect()
}

fn clients_label(clients: &[&str]) -> String {
    if clients.is_empty() {
        "Docker and Helm not found; registry login is optional".into()
    } else {
        clients.join(", ")
    }
}

pub fn status(targets: &[Target], options: &Options) -> Result<()> {
    let mut reports = Vec::new();
    let mut failures = Vec::new();
    for target in targets {
        match target.provider.cloud().validate(target, options) {
            Ok(identity) => reports.push((target, identity)),
            Err(error) => failures.push(String::from(error)),
        }
    }
    print_status(&reports, options);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

fn print_status(reports: &[(&Target, Identity)], options: &Options) {
    if options.json {
        let values = reports
            .iter()
            .map(|(target, identity)| status_json(target, identity));
        println!("{}", values.collect::<Value>());
    } else if !options.quiet {
        let blocks: Vec<_> = reports
            .iter()
            .map(|(target, identity)| status_text(target, identity))
            .collect();
        print!("{}", blocks.join("\n"));
    }
}

fn status_json(target: &Target, identity: &Identity) -> Value {
    let mut value = catalog::target_json(target);
    value["account"] = json!(identity.account);
    value["principal"] = json!(identity.principal);
    value["identity"] = json!(identity.display_name());
    value["credentials"] = json!("valid");
    value["shell_hook"] = json!(shell::hook_active());
    value["registry_clients"] = json!(client_names());
    value
}

fn status_text(target: &Target, identity: &Identity) -> String {
    let hook = if shell::hook_active() {
        "active"
    } else {
        "not installed"
    };
    [
        ("Target", target.qualified_name().green().bold().to_string()),
        ("Provider", target.provider.label().into()),
        ("Region", or_not_configured(target.region.as_deref())),
        ("Account", identity.account.clone()),
        ("Identity", identity.display_name().into()),
        ("Credentials", "valid".green().to_string()),
        ("Shell hook", hook.into()),
        ("Clients", clients_label(&client_names())),
    ]
    .into_iter()
    .map(|(label, value)| format!("{label:<14} {value}\n"))
    .collect()
}

fn or_not_configured(value: Option<&str>) -> String {
    value.unwrap_or("not configured").to_string()
}
