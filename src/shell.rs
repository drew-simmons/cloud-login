use crate::Result;
use crate::cli::Shell;
use crate::process::{EnvChange, env_path, env_text};
use std::fs;
use std::path::Path;

pub const CURRENT_VARIABLE: &str = "CLOUD_LOGIN_CURRENT";
const ENV_FILE_VARIABLE: &str = "CLOUD_LOGIN_ENV_FILE";

pub fn hook_active() -> bool {
    env_path(ENV_FILE_VARIABLE).is_some()
}

/// Hands environment changes to the shell hook, which sources the file.
pub fn export(changes: &[EnvChange]) -> Result<()> {
    let Some(path) = env_path(ENV_FILE_VARIABLE) else {
        return Ok(());
    };
    let shell = match env_text("CLOUD_LOGIN_HOOK_SHELL").as_deref() {
        Some("fish") => Shell::Fish,
        _ => Shell::Zsh,
    };
    fs::write(&path, render(changes, shell))
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

pub fn render(changes: &[EnvChange], shell: Shell) -> String {
    changes
        .iter()
        .map(|change| match (shell, change) {
            (Shell::Fish, EnvChange::Set(name, value)) => {
                format!("set -gx {name} {}\n", quote_fish(value))
            }
            (Shell::Fish, EnvChange::Unset(name)) => format!("set -e {name}\n"),
            (_, EnvChange::Set(name, value)) => format!("export {name}={}\n", quote_posix(value)),
            (_, EnvChange::Unset(name)) => format!("unset {name}\n"),
        })
        .collect()
}

fn quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn quote_fish(value: &str) -> String {
    format!("'{}'", value.replace('\\', r"\\").replace('\'', r"\'"))
}

pub fn quote_if_needed(value: &str) -> String {
    let is_plain = value
        .chars()
        .all(|character| character.is_alphanumeric() || "-_.:/@+".contains(character));
    if is_plain {
        value.to_string()
    } else {
        quote_posix(value)
    }
}

pub fn setup_hint() -> String {
    let shell = env_text("SHELL").unwrap_or_default();
    match Path::new(&shell).file_name().and_then(|name| name.to_str()) {
        Some("fish") => "cloud-login init fish | source".into(),
        Some("bash") => "eval \"$(cloud-login init bash)\"".into(),
        _ => "eval \"$(cloud-login init zsh)\"".into(),
    }
}

pub fn hook(shell: Shell) -> String {
    match shell {
        Shell::Bash => POSIX_HOOK.replace("@SHELL@", "bash"),
        Shell::Zsh => POSIX_HOOK.replace("@SHELL@", "zsh"),
        Shell::Fish => FISH_HOOK.to_string(),
    }
}

pub fn completions(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => BASH_COMPLETIONS,
        Shell::Zsh => ZSH_COMPLETIONS,
        Shell::Fish => FISH_COMPLETIONS,
    }
}

const POSIX_HOOK: &str = r#"cloud-login() {
  local cloud_login_file cloud_login_status
  cloud_login_file="$(command mktemp "${TMPDIR:-/tmp}/cloud-login.XXXXXX")" || return 1
  CLOUD_LOGIN_ENV_FILE="$cloud_login_file" CLOUD_LOGIN_HOOK_SHELL=@SHELL@ command cloud-login "$@"
  cloud_login_status=$?
  if [ "$cloud_login_status" -eq 0 ] && [ -s "$cloud_login_file" ]; then
    . "$cloud_login_file"
  fi
  command rm -f "$cloud_login_file"
  return "$cloud_login_status"
}
eval "$(command cloud-login env @SHELL@)"
"#;

const FISH_HOOK: &str = r#"function cloud-login
    set -l cloud_login_tmp /tmp
    if set -q TMPDIR
        set cloud_login_tmp $TMPDIR
    end
    set -l cloud_login_file (command mktemp "$cloud_login_tmp/cloud-login.XXXXXX")
    or return 1
    env CLOUD_LOGIN_ENV_FILE="$cloud_login_file" CLOUD_LOGIN_HOOK_SHELL=fish cloud-login $argv
    set -l cloud_login_status $status
    if test $cloud_login_status -eq 0; and test -s "$cloud_login_file"
        source "$cloud_login_file"
    end
    command rm -f "$cloud_login_file"
    return $cloud_login_status
end
command cloud-login env fish | source
"#;

// Bash splits words on `:`, so the script completes the raw text before the
// cursor and drops the part up to the last colon from each reply.
const BASH_COMPLETIONS: &str = r#"_cloud_login() {
  local current candidate candidates prefix=""
  current="${COMP_LINE:0:COMP_POINT}"
  current="${current##*[[:space:]]}"
  case "${COMP_WORDS[1]-}" in
    init|completions) candidates=$'bash\nzsh\nfish' ;;
    login|status|doctor) candidates="$(command cloud-login list --quiet 2>/dev/null)" ;;
    *)
      candidates=$'current\nlist\nstatus\ndoctor\nlogin\ninit\ncompletions\nhelp\n-\n--no-registry\n--no-adc\n--registry\n--quiet\n--json\n--verbose\n'
      candidates+="$(command cloud-login list --quiet 2>/dev/null)"
      ;;
  esac
  if [[ "$current" == *:* && "$COMP_WORDBREAKS" == *:* ]]; then
    prefix="${current%:*}:"
  fi
  COMPREPLY=()
  while IFS= read -r candidate; do
    if [[ -n "$candidate" && "$candidate" == "$current"* ]]; then
      COMPREPLY+=("$(printf '%q' "${candidate#"$prefix"}")")
    fi
  done <<< "$candidates"
}
complete -F _cloud_login cloud-login
"#;

const ZSH_COMPLETIONS: &str = r#"#compdef cloud-login
_cloud_login() {
  local -a commands targets
  commands=(current list status doctor login init completions help - --no-registry --no-adc --registry --quiet --json --verbose)
  if [[ CURRENT -gt 2 && ( "$words[2]" == init || "$words[2]" == completions ) ]]; then
    compadd -- bash zsh fish
    return
  fi
  targets=("${(@f)$(command cloud-login list --quiet 2>/dev/null)}")
  if (( CURRENT == 2 )); then
    compadd -- "${commands[@]}"
  fi
  compadd -- "${(@)targets:#}"
}
compdef _cloud_login cloud-login
"#;

const FISH_COMPLETIONS: &str = r#"complete -c cloud-login -f
complete -c cloud-login -n '__fish_use_subcommand' -a 'current list status doctor login init completions help -'
complete -c cloud-login -n '__fish_use_subcommand' -a '(command cloud-login list --quiet 2>/dev/null)'
complete -c cloud-login -n '__fish_seen_subcommand_from login status doctor' -a '(command cloud-login list --quiet 2>/dev/null)'
complete -c cloud-login -n '__fish_seen_subcommand_from init completions' -a 'bash zsh fish'
complete -c cloud-login -l no-registry -d 'Skip registry login'
complete -c cloud-login -l no-adc -d 'Skip Application Default Credentials'
complete -c cloud-login -s r -l registry -r -d 'Registry to sign in to'
complete -c cloud-login -s q -l quiet -d 'Suppress progress output'
complete -c cloud-login -l json -d 'Emit JSON'
complete -c cloud-login -s v -l verbose -d 'Show detailed diagnostics'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_values_for_each_shell() {
        let changes = [
            EnvChange::Set("NAME", r"it's $(x) \".into()),
            EnvChange::Unset("OLD"),
        ];
        assert_eq!(
            render(&changes, Shell::Bash),
            "export NAME='it'\\''s $(x) \\'\nunset OLD\n"
        );
        assert_eq!(
            render(&changes, Shell::Fish),
            "set -gx NAME 'it\\'s $(x) \\\\'\nset -e OLD\n"
        );
        assert_eq!(quote_if_needed("aws:dev"), "aws:dev");
        assert_eq!(quote_if_needed("azure:My Sub"), "'azure:My Sub'");
    }
}
