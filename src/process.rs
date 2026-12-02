use crate::color::Colorize;
use crate::{Options, Result};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EnvChange {
    Set(&'static str, String),
    Unset(&'static str),
}

pub struct Invocation<'a> {
    pub program: &'a str,
    pub args: Vec<&'a str>,
    pub environment: Vec<EnvChange>,
}

impl Invocation<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(self.program);
        command.args(&self.args);
        for change in &self.environment {
            match change {
                EnvChange::Set(name, value) => command.env(name, value),
                EnvChange::Unset(name) => command.env_remove(name),
            };
        }
        command
    }

    fn trace(&self, options: &Options) {
        if options.verbose {
            eprintln!(
                "{} {} {}",
                "+".dimmed(),
                self.program,
                self.args.join(" ").dimmed()
            );
        }
    }

    pub fn capture(&self, options: &Options) -> Result<Output> {
        self.trace(options);
        self.command()
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("could not run {}: {error}", self.program))
    }

    /// Runs an interactive command with its stdout sent to stderr, so `--json`
    /// output stays parseable.
    pub fn interact(&self, options: &Options) -> Result<()> {
        self.trace(options);
        let status = self
            .command()
            .stdout(Stdio::from(io::stderr()))
            .status()
            .map_err(|error| format!("could not start {}: {error}", self.program))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "`{} {}` failed with {status}",
                self.program,
                self.args.join(" ")
            ))
        }
    }

    pub fn feed(&self, input: &[u8], options: &Options) -> Result<Output> {
        self.trace(options);
        let mut child = self
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("could not start {}: {error}", self.program))?;
        let written = child.stdin.take().map(|mut stdin| stdin.write_all(input));
        let output = child
            .wait_with_output()
            .map_err(|error| format!("could not wait for {}: {error}", self.program))?;
        check_input(self.program, written, &output)?;
        Ok(output)
    }
}

/// A child that fails early closes its stdin. Its own error is then more useful
/// than the broken pipe.
fn check_input(program: &str, written: Option<io::Result<()>>, output: &Output) -> Result<()> {
    match written {
        Some(Err(error)) if output.status.success() => {
            Err(format!("could not send input to {program}: {error}"))
        }
        _ => Ok(()),
    }
}

pub fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub fn output_detail(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if stderr.trim().is_empty() {
        stdout_text(output)
    } else {
        stderr.trim().to_string()
    };
    detail.replace('\n', " ")
}

pub fn command_error(context: &str, output: &Output) -> String {
    let detail = output_detail(output);
    if detail.is_empty() {
        format!("{context} ({})", output.status)
    } else {
        format!("{context}: {detail}")
    }
}

pub fn contains_any(value: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|pattern| value.contains(pattern))
}

pub fn require_command(command: &str) -> Result<()> {
    if command_exists(command) {
        Ok(())
    } else {
        Err(format!("'{command}' was not found in PATH"))
    }
}

pub fn command_exists(command: &str) -> bool {
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths).any(|directory| is_executable(&directory.join(command)))
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

pub fn create_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .and_then(|()| restrict_to_owner(path))
        .map_err(|error| format!("could not create {}: {error}", path.display()))
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub fn read_optional(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

pub fn home_dir() -> Option<PathBuf> {
    env_path("HOME")
}

pub fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn env_text(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn env_list(name: &str) -> Vec<String> {
    env_text(name)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn env_flag(name: &str) -> bool {
    env_text(name)
        .is_some_and(|value| !matches!(value.to_ascii_lowercase().as_str(), "0" | "false" | "no"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn prefers_the_childs_error_over_a_broken_pipe() {
        let invocation = Invocation {
            program: "/bin/sh",
            args: vec!["-c", "echo denied >&2; exit 1"],
            environment: Vec::new(),
        };
        let output = invocation
            .feed(&vec![b'x'; 1 << 20], &Options::default())
            .unwrap();
        assert_eq!(
            command_error("login failed", &output),
            "login failed: denied"
        );
    }

    #[test]
    fn reports_programs_that_cannot_start() {
        let invocation = Invocation {
            program: "/missing/cloud-cli",
            args: Vec::new(),
            environment: Vec::new(),
        };
        let options = Options::default();
        assert!(invocation.capture(&options).is_err());
        assert!(invocation.interact(&options).is_err());
        assert!(invocation.feed(b"", &options).is_err());
    }
}
