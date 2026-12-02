use crate::Result;
use crate::process::{env_path, home_dir, read_optional};
use crate::provider::{Provider, Selection};
use std::fs;
use std::path::{Path, PathBuf};

const RECENT_LIMIT: usize = 8;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct State {
    pub current: Option<Selection>,
    pub previous: Option<Selection>,
    pub active: Vec<Selection>,
    pub recent: Vec<Selection>,
}

impl State {
    pub fn load() -> Result<Self> {
        Ok(Self::parse(&read_optional(&state_path()?)?))
    }

    fn parse(contents: &str) -> Self {
        let mut state = Self::default();
        for line in contents.lines() {
            state.apply_line(line);
        }
        state.recent.truncate(RECENT_LIMIT);
        state
    }

    fn apply_line(&mut self, line: &str) {
        let entry = line
            .split_once('=')
            .and_then(|(key, value)| Some((key, Selection::parse(value)?)));
        match entry {
            Some(("current", selection)) => self.current = Some(selection),
            Some(("previous", selection)) => self.previous = Some(selection),
            Some((key, selection)) => self.apply_list_entry(key, selection),
            None => {}
        }
    }

    fn apply_list_entry(&mut self, key: &str, selection: Selection) {
        match key {
            "active" => self.set_active(selection),
            "recent" if !self.recent.contains(&selection) => self.recent.push(selection),
            _ => {}
        }
    }

    pub fn active_id(&self, provider: Provider) -> Option<&str> {
        self.active
            .iter()
            .find(|selection| selection.provider == provider)
            .map(|selection| selection.id.as_str())
    }

    fn set_active(&mut self, selection: Selection) {
        self.active
            .retain(|active| active.provider != selection.provider);
        self.active.push(selection);
    }

    pub fn select(&mut self, selection: Selection) {
        if self.current.as_ref() != Some(&selection) {
            self.previous = self.current.replace(selection.clone());
        }
        self.set_active(selection.clone());
        self.recent.retain(|recent| recent != &selection);
        self.recent.insert(0, selection);
        self.recent.truncate(RECENT_LIMIT);
    }

    pub fn save(&self) -> Result<()> {
        let path = state_path()?;
        write_atomically(&path, &self.render())
            .map_err(|error| format!("could not update {}: {error}", path.display()))
    }

    fn render(&self) -> String {
        let current = self.current.iter().map(|value| ("current", value));
        let previous = self.previous.iter().map(|value| ("previous", value));
        let active = self.active.iter().map(|value| ("active", value));
        let recent = self.recent.iter().map(|value| ("recent", value));
        current
            .chain(previous)
            .chain(active)
            .chain(recent)
            .map(|(key, selection)| format!("{key}={selection}\n"))
            .collect()
    }
}

fn write_atomically(path: &Path, contents: &str) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    fs::write(&temporary, contents)?;
    fs::rename(&temporary, path)
}

pub fn state_dir() -> Result<PathBuf> {
    env_path("CLOUD_LOGIN_HOME")
        .or_else(|| env_path("XDG_STATE_HOME").map(|path| path.join("cloud-login")))
        .or_else(|| home_dir().map(|path| path.join(".local/state/cloud-login")))
        .ok_or_else(|| "could not determine the state directory; set CLOUD_LOGIN_HOME".into())
}

pub fn state_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("state"))
}

pub fn is_managed(path: &Path) -> bool {
    state_dir().is_ok_and(|directory| path.starts_with(directory))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(value: &str) -> Selection {
        Selection::parse(value).unwrap()
    }

    #[test]
    fn selecting_keeps_one_active_target_per_provider() {
        let mut state = State::default();
        for value in ["aws:dev", "azure:1234", "aws:prod"] {
            state.select(selection(value));
        }
        assert_eq!(state.active_id(Provider::Aws), Some("prod"));
        assert_eq!(state.active_id(Provider::Azure), Some("1234"));
        assert_eq!(state.active_id(Provider::Gcp), None);
        assert_eq!(state.previous, Some(selection("azure:1234")));
        assert_eq!(State::parse(&state.render()), state);
    }

    #[test]
    fn ignores_unknown_lines_and_limits_recent_entries() {
        let recents: String = (0..12).map(|n| format!("recent=aws:p{n}\n")).collect();
        let state = State::parse(&format!("junk\ncurrent=other:x\nnew=aws:x\n{recents}"));
        assert_eq!(state.current, None);
        assert_eq!(state.recent.len(), RECENT_LIMIT);
    }
}
