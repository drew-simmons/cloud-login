//! Finds, orders, and displays targets across the enabled providers.

use crate::color::Colorize;
use crate::process::env_text;
use crate::provider::{Provider, Providers, Selection, Target, join_commands};
use crate::shell::{CURRENT_VARIABLE, quote_if_needed};
use crate::state::State;
use crate::{Options, Result, warn};
use inquire::{Select, error::InquireError};
use serde_json::{Value, json};
use std::fmt;
use std::io::{self, IsTerminal};

pub struct Catalog {
    pub providers: Providers,
    pub state: State,
}

impl Catalog {
    pub fn load() -> Result<Self> {
        Ok(Self {
            providers: Providers::from_env()?,
            state: State::load()?,
        })
    }

    /// Discovers targets on one provider, or on every enabled provider. One
    /// broken provider does not hide the others.
    fn discover(&self, provider: Option<Provider>) -> Result<Vec<Target>> {
        if let Some(provider) = provider {
            self.providers.require(provider)?;
            return require_targets(provider.cloud().discover()?, &[provider]);
        }
        self.discover_enabled()
    }

    fn discover_enabled(&self) -> Result<Vec<Target>> {
        let enabled = self.providers.require_any()?;
        let mut targets = Vec::new();
        for provider in &enabled {
            match provider.cloud().discover() {
                Ok(found) => targets.extend(found),
                Err(error) => warn(format!("skipped {}: {error}", provider.label())),
            }
        }
        require_targets(targets, &enabled)
    }

    pub fn find(&self, requested: &str) -> Result<Target> {
        match parse_request(requested) {
            (Some(provider), "") => self.active_on(provider),
            (provider, name) => self.find_on(provider, name),
        }
    }

    fn active_on(&self, provider: Provider) -> Result<Target> {
        self.providers.require(provider)?;
        self.active()
            .into_iter()
            .find(|target| target.provider == provider)
            .ok_or_else(|| format!("no active {} target", provider.label()))
    }

    fn find_on(&self, provider: Option<Provider>, name: &str) -> Result<Target> {
        resolve(name, &self.discover(provider)?)
    }

    /// Finds the target for a switch. Opens the picker without a name.
    pub fn choose(&self, requested: Option<&str>) -> Result<Target> {
        match requested.map(parse_request) {
            None => self.pick(None),
            Some((Some(provider), "")) => self.pick(Some(provider)),
            Some((None, "-")) => self.previous(),
            Some((provider, name)) => self.find_on(provider, name),
        }
    }

    fn previous(&self) -> Result<Target> {
        let current = self.state.current.as_ref();
        let mut candidates = self.state.previous.iter().chain(&self.state.recent);
        let selection = candidates
            .find(|selection| Some(*selection) != current && self.is_usable(selection))
            .ok_or("no previous target")?;
        let targets = self.discover(Some(selection.provider))?;
        resolve(&selection.id, &targets)
    }

    fn is_usable(&self, selection: &Selection) -> bool {
        match self.providers.require(selection.provider) {
            Ok(()) => true,
            Err(error) => {
                warn(format!("skipped previous target {selection}: {error}"));
                false
            }
        }
    }

    fn active_id(&self, provider: Provider) -> Option<String> {
        provider
            .cloud()
            .shell_target_id()
            .or_else(|| self.state.active_id(provider).map(str::to_string))
    }

    pub fn is_active(&self, target: &Target) -> bool {
        self.active_id(target.provider).as_ref() == Some(&target.id)
    }

    /// Active targets on the enabled providers.
    pub fn active(&self) -> Vec<Target> {
        self.restore(|provider| self.active_id(provider))
    }

    /// Saved targets on the enabled providers, whatever this shell selects.
    pub fn saved(&self) -> Vec<Target> {
        self.restore(|provider| self.state.active_id(provider).map(str::to_string))
    }

    fn restore(&self, id: impl Fn(Provider) -> Option<String>) -> Vec<Target> {
        self.providers
            .enabled()
            .into_iter()
            .filter_map(|provider| restore_target(provider, &id(provider)?))
            .collect()
    }

    pub fn require_active(&self) -> Result<Vec<Target>> {
        self.providers.require_any()?;
        let active = self.active();
        if active.is_empty() {
            Err("no active target; run `cloud-login` first".into())
        } else {
            Ok(active)
        }
    }

    pub fn latest(&self) -> Result<Target> {
        let selection = env_text(CURRENT_VARIABLE)
            .and_then(|value| Selection::parse(&value))
            .or_else(|| self.state.current.clone())
            .ok_or("no active target; run `cloud-login` first")?;
        self.find(&selection.to_string())
    }

    fn rows(&self, provider: Option<Provider>) -> Result<Vec<Row>> {
        let targets = self.discover(provider)?;
        let show_provider = provider.is_none() && self.providers.enabled().len() > 1;
        Ok(self
            .ordered(targets)
            .into_iter()
            .map(|target| Row {
                marker: self.marker(&target),
                show_provider,
                target,
            })
            .collect())
    }

    fn marker(&self, target: &Target) -> Marker {
        if self.is_active(target) {
            Marker::Active
        } else if self.state.previous == Some(target.selection()) {
            Marker::Previous
        } else {
            Marker::None
        }
    }

    fn ordered(&self, mut targets: Vec<Target>) -> Vec<Target> {
        targets.sort_by_key(|target| self.rank(target));
        targets
    }

    /// Active targets first, then the previous one, then recent ones.
    fn rank(&self, target: &Target) -> usize {
        let selection = target.selection();
        match self.marker(target) {
            Marker::Active => 0,
            Marker::Previous => 1,
            Marker::None => self
                .state
                .recent
                .iter()
                .position(|recent| *recent == selection)
                .map_or(usize::MAX, |position| position + 2),
        }
    }

    fn pick(&self, provider: Option<Provider>) -> Result<Target> {
        let rows = self.rows(provider)?;
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err("interactive selection requires a terminal; pass a target name".into());
        }
        prompt(rows)
    }

    pub fn print_list(&self, options: &Options) -> Result<()> {
        print_rows(&self.rows(None)?, options);
        Ok(())
    }
}

fn print_rows(rows: &[Row], options: &Options) {
    if options.json {
        println!("{}", rows.iter().map(Row::json).collect::<Value>());
    } else if options.quiet || !io::stdout().is_terminal() {
        print_names(rows);
    } else {
        print!("{}", table(rows));
    }
}

fn restore_target(provider: Provider, id: &str) -> Option<Target> {
    provider.cloud().restore(id).unwrap_or_else(|error| {
        warn(format!("skipped {}: {error}", provider.label()));
        None
    })
}

fn table(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| format!("{} {}\n", row.marker.colored(), row.columns()))
        .collect()
}

/// Prints names that are valid targets: qualified when another provider has the
/// same name.
fn print_names(rows: &[Row]) {
    for row in rows {
        let matches = rows
            .iter()
            .filter(|other| other.target.matches(&row.target.name))
            .count();
        if matches > 1 {
            println!("{}", row.target.qualified_name());
        } else {
            println!("{}", row.target.name);
        }
    }
}

fn prompt(rows: Vec<Row>) -> Result<Target> {
    let page_size = rows.len().min(12);
    Select::new("Cloud target", rows)
        .with_page_size(page_size)
        .with_help_message("↑↓ move • type filter • enter select • esc cancel")
        .prompt()
        .map(|row| row.target)
        .map_err(selection_error)
}

/// An empty message means that the user canceled.
fn selection_error(error: InquireError) -> String {
    match error {
        InquireError::OperationCanceled | InquireError::OperationInterrupted => String::new(),
        other => format!("could not read selection: {other}"),
    }
}

pub fn target_json(target: &Target) -> Value {
    json!({
        "provider": target.provider.key(),
        "name": target.name,
        "id": target.id,
        "region": target.region,
        "account": target.account,
        "auth": target.auth,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Marker {
    Active,
    Previous,
    None,
}

impl Marker {
    fn symbol(self) -> &'static str {
        match self {
            Self::Active => "●",
            Self::Previous => "↩",
            Self::None => " ",
        }
    }

    fn colored(self) -> String {
        match self {
            Self::Active => self.symbol().green().to_string(),
            _ => self.symbol().cyan().to_string(),
        }
    }
}

struct Row {
    target: Target,
    marker: Marker,
    show_provider: bool,
}

impl Row {
    fn columns(&self) -> String {
        let target = &self.target;
        let provider = if self.show_provider {
            format!("{:<6} ", target.provider.key())
        } else {
            String::new()
        };
        format!(
            "{:<24} {provider}{:<15} {:<11} {}",
            target.name,
            target.region.as_deref().unwrap_or("—"),
            target.auth,
            target.account.as_deref().unwrap_or_default()
        )
    }

    fn json(&self) -> Value {
        let mut value = target_json(&self.target);
        value["current"] = json!(self.marker == Marker::Active);
        value["previous"] = json!(self.marker == Marker::Previous);
        value
    }
}

impl fmt::Display for Row {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.marker.symbol(), self.columns())
    }
}

/// Splits `azure:dev` only when the prefix is a known provider. A bare `azure`
/// means the same as `azure:`.
fn parse_request(requested: &str) -> (Option<Provider>, &str) {
    let (key, name) = requested.split_once(':').unwrap_or((requested, ""));
    match Provider::parse(key) {
        Some(provider) => (Some(provider), name),
        None => (None, requested),
    }
}

fn require_targets(targets: Vec<Target>, providers: &[Provider]) -> Result<Vec<Target>> {
    if targets.is_empty() {
        Err(format!(
            "no cloud targets found; run {} first",
            join_commands(providers, Provider::setup_command)
        ))
    } else {
        Ok(targets)
    }
}

fn resolve(name: &str, targets: &[Target]) -> Result<Target> {
    let matches: Vec<&Target> = targets
        .iter()
        .filter(|target| target.matches(name))
        .collect();
    match matches.as_slice() {
        [target] => Ok((*target).clone()),
        [] => Err(not_found(name, targets)),
        _ => Err(ambiguous(name, &matches)),
    }
}

fn ambiguous(name: &str, matches: &[&Target]) -> String {
    let names: Vec<_> = matches
        .iter()
        .map(|target| quote_if_needed(&target.qualified_name()))
        .collect();
    format!(
        "'{name}' matches several targets; use one of: {}",
        names.join(", ")
    )
}

fn not_found(name: &str, targets: &[Target]) -> String {
    let hint = targets
        .iter()
        .map(|target| (edit_distance(name, &target.name), target))
        .filter(|(distance, _)| *distance <= 3)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, target)| format!("; did you mean '{}'?", target.qualified_name()))
        .unwrap_or_default();
    format!("target '{name}' was not found{hint}")
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right_chars: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right_chars.len()).collect();
    for (left_index, left_char) in left.chars().enumerate() {
        let mut current = vec![left_index + 1];
        for (right_index, right_char) in right_chars.iter().enumerate() {
            let substitution = previous[right_index] + usize::from(left_char != *right_char);
            current.push(
                (current[right_index] + 1)
                    .min(previous[right_index + 1] + 1)
                    .min(substitution),
            );
        }
        previous = current;
    }
    previous[right_chars.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_requests_only_on_known_providers() {
        assert_eq!(parse_request("azure:dev"), (Some(Provider::Azure), "dev"));
        for request in ["gcp", "gcp:", "google", "google:"] {
            assert_eq!(parse_request(request), (Some(Provider::Gcp), ""));
        }
        assert_eq!(parse_request("team:dev"), (None, "team:dev"));
    }

    #[test]
    fn computes_edit_distance() {
        assert_eq!(edit_distance("prod", "prod"), 0);
        assert_eq!(edit_distance("prd", "prod"), 1);
        assert_eq!(edit_distance("dev", "production"), 9);
    }

    #[test]
    fn treats_cancellation_as_an_empty_error() {
        assert_eq!(selection_error(InquireError::OperationCanceled), "");
        assert!(selection_error(InquireError::NotTTY).contains("could not read"));
    }

    #[test]
    fn shows_the_provider_column_only_when_asked() {
        let mut row = Row {
            target: Target::new(Provider::Gcp, "dev"),
            marker: Marker::Active,
            show_provider: true,
        };
        assert!(row.to_string().contains(" gcp "));
        assert!(table(std::slice::from_ref(&row)).contains('●'));
        row.show_provider = false;
        row.marker = Marker::Previous;
        assert!(!row.to_string().contains("gcp"));
        assert!(table(&[row]).contains('↩'));
    }
}
