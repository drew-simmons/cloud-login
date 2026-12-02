mod catalog;
mod cli;
mod color;
mod process;
mod provider;
mod registry;
mod report;
mod shell;
mod state;

use crate::color::Colorize;
use catalog::{Catalog, target_json};
use clap::Parser;
use cli::{Cli, CliCommand, Options, Shell, ShellCommand, TargetCommand};
use process::EnvChange;
use provider::{AuthError, Identity, Provider, Target};
use serde_json::{Value, json};
use std::fmt;
use std::io::{self, IsTerminal};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, String>;

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_empty() => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{} {error}", "error:".red().bold());
            ExitCode::FAILURE
        }
    }
}

fn warn(message: impl fmt::Display) {
    eprintln!("{} {message}", "warning:".yellow().bold());
}

fn run(cli: Cli) -> Result<()> {
    match (cli.target, cli.command) {
        (Some(_), Some(_)) => Err("a target cannot be used with a command".into()),
        (target, None) => switch(target.as_deref(), &cli.options),
        (None, Some(command)) => run_command(command, &cli.options),
    }
}

fn run_command(command: CliCommand, options: &Options) -> Result<()> {
    match command {
        CliCommand::Current => current(options),
        CliCommand::List => Catalog::load().and_then(|catalog| catalog.print_list(options)),
        CliCommand::Target(command) => run_target_command(command, options),
        CliCommand::Shell(command) => run_shell_command(command, options),
    }
}

fn run_target_command(command: TargetCommand, options: &Options) -> Result<()> {
    match command {
        TargetCommand::Status { target } => status(target.as_deref(), options),
        TargetCommand::Doctor { target } => doctor(target.as_deref(), options),
        TargetCommand::Login { target } => login(target.as_deref(), options),
    }
}

fn run_shell_command(command: ShellCommand, options: &Options) -> Result<()> {
    let output = match command {
        ShellCommand::Init { shell } => shell::hook(shell),
        ShellCommand::Completions { shell } => shell::completions(shell).to_string(),
        ShellCommand::Env { shell } => saved_environment(shell, options)?,
    };
    print!("{output}");
    Ok(())
}

fn switch(requested: Option<&str>, options: &Options) -> Result<()> {
    let mut catalog = Catalog::load()?;
    let target = catalog.choose(requested)?;
    registry::reject_foreign_registries(target.provider, &options.registries)?;
    let identity = ensure_credentials(&target, options)?;
    catalog.state.select(target.selection());
    activate(&catalog, &target, &identity, options)
}

fn activate(
    catalog: &Catalog,
    target: &Target,
    identity: &Identity,
    options: &Options,
) -> Result<()> {
    let cloud = target.provider.cloud();
    catalog.state.save()?;
    if let Err(error) = cloud.prepare_sdk_credentials(target, false, options) {
        warn(error);
    }
    export_target(target, options)?;
    print_activation(target, identity, options);
    if let Err(error) = login_registries(target, identity, options) {
        warn(format!("{error}\nretry with `{}`", target.login_command()));
    }
    print_shell_tip(options);
    Ok(())
}

fn ensure_credentials(target: &Target, options: &Options) -> Result<Identity> {
    options.progress(format!(
        "Validating credentials for {}…",
        target.qualified_name()
    ));
    match target.provider.cloud().validate(target, options) {
        Err(AuthError::SignInRequired(reason)) => renew_credentials(target, &reason, options),
        result => result.map_err(String::from),
    }
}

fn renew_credentials(target: &Target, reason: &str, options: &Options) -> Result<Identity> {
    sign_in(target, options)
        .map_err(|error| format!("credentials are unavailable ({reason}); {error}"))?;
    Ok(target.provider.cloud().validate(target, options)?)
}

fn sign_in(target: &Target, options: &Options) -> Result<()> {
    options.notice(format!(
        "opening {} sign-in for {}…",
        target.provider.label(),
        target.name
    ));
    target.provider.cloud().sign_in(target, options)
}

fn login_registries(target: &Target, identity: &Identity, options: &Options) -> Result<()> {
    if options.skips_registry() {
        Ok(())
    } else {
        registry::login(target, identity, options)
    }
}

fn target_environment(target: &Target, options: &Options) -> Result<Vec<EnvChange>> {
    target.provider.cloud().shell_environment(target, options)
}

fn export_target(target: &Target, options: &Options) -> Result<()> {
    let mut changes = target_environment(target, options)?;
    changes.push(EnvChange::Set(
        shell::CURRENT_VARIABLE,
        target.selection().to_string(),
    ));
    shell::export(&changes)
}

fn print_activation(target: &Target, identity: &Identity, options: &Options) {
    let hook_active = shell::hook_active();
    if options.json {
        let mut value = target_json(target);
        value["account"] = json!(identity.account);
        value["identity"] = json!(identity.principal);
        value["shell_active"] = json!(hook_active);
        println!("{value}");
    } else if !options.quiet {
        let verb = if hook_active { "Active" } else { "Selected" };
        println!(
            "{} {} {}  {}  {}  {}",
            "✓".green().bold(),
            verb.dimmed(),
            target.qualified_name().green().bold(),
            identity.account.dimmed(),
            target.region.as_deref().unwrap_or("no-region").dimmed(),
            identity.display_name().dimmed(),
        );
    }
}

fn print_shell_tip(options: &Options) {
    if needs_shell_tip(options) {
        eprintln!(
            "{} shell unchanged; run {} once to activate future selections",
            "tip:".cyan().bold(),
            shell::setup_hint().cyan()
        );
    }
}

fn needs_shell_tip(options: &Options) -> bool {
    !shell::hook_active() && !options.is_silent() && io::stdout().is_terminal()
}

fn login(requested: Option<&str>, options: &Options) -> Result<()> {
    let catalog = Catalog::load()?;
    let target = requested.map_or_else(|| catalog.latest(), |name| catalog.find(name))?;
    let identity = authenticate(&target, options)?;
    finish_login(&catalog, &target, &identity, options)
}

fn authenticate(target: &Target, options: &Options) -> Result<Identity> {
    let cloud = target.provider.cloud();
    registry::reject_foreign_registries(target.provider, &options.registries)?;
    sign_in(target, options)?;
    let identity = cloud.validate(target, options)?;
    cloud.prepare_sdk_credentials(target, true, options)?;
    Ok(identity)
}

fn finish_login(
    catalog: &Catalog,
    target: &Target,
    identity: &Identity,
    options: &Options,
) -> Result<()> {
    if catalog.is_active(target) {
        export_target(target, options)?;
    }
    login_registries(target, identity, options)?;
    print_login(target, identity, options);
    Ok(())
}

fn print_login(target: &Target, identity: &Identity, options: &Options) {
    if options.json {
        let mut value = target_json(target);
        value["account"] = json!(identity.account);
        value["authenticated"] = json!(true);
        println!("{value}");
    } else if !options.quiet {
        println!(
            "{} {}",
            "✓ Authenticated".green().bold(),
            target.qualified_name().bold()
        );
    }
}

fn current(options: &Options) -> Result<()> {
    let active = Catalog::load()?.require_active()?;
    if options.json {
        println!("{}", active.iter().map(target_json).collect::<Value>());
    } else {
        for target in active {
            println!("{}", target.qualified_name());
        }
    }
    Ok(())
}

fn status(requested: Option<&str>, options: &Options) -> Result<()> {
    let catalog = Catalog::load()?;
    let targets = match requested {
        Some(requested) => vec![catalog.find(requested)?],
        None => catalog.require_active()?,
    };
    report::status(&targets, options)
}

fn doctor(requested: Option<&str>, options: &Options) -> Result<()> {
    let catalog = Catalog::load()?;
    match requested {
        Some(requested) => {
            let target = catalog.find(requested)?;
            let scope = [target.provider];
            report::doctor(&catalog.providers, &scope, &[target], options)
        }
        None => report::doctor(
            &catalog.providers,
            &Provider::ALL,
            &catalog.active(),
            options,
        ),
    }
}

fn saved_environment(shell: Shell, options: &Options) -> Result<String> {
    let catalog = Catalog::load()?;
    let saved = catalog.saved();
    let mut changes = Vec::new();
    for target in &saved {
        changes.extend(target_environment(target, options)?);
    }
    changes.extend(
        catalog
            .state
            .current
            .filter(|current| saved.iter().any(|target| target.selection() == *current))
            .map(|current| EnvChange::Set(shell::CURRENT_VARIABLE, current.to_string())),
    );
    Ok(shell::render(&changes, shell))
}
