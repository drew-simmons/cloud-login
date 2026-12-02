use std::env;
use std::fmt::Display;
use std::io::{self, IsTerminal};

pub trait Colorize: Display {
    fn bold(&self) -> String {
        paint(self, "1", colors_enabled())
    }

    fn dimmed(&self) -> String {
        paint(self, "2", colors_enabled())
    }

    fn red(&self) -> String {
        paint(self, "31", colors_enabled())
    }

    fn green(&self) -> String {
        paint(self, "32", colors_enabled())
    }

    fn yellow(&self) -> String {
        paint(self, "33", colors_enabled())
    }

    fn cyan(&self) -> String {
        paint(self, "36", colors_enabled())
    }
}

impl<T: Display + ?Sized> Colorize for T {}

fn colors_enabled() -> bool {
    env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal() && io::stderr().is_terminal()
}

fn paint(value: &(impl Display + ?Sized), code: &str, enabled: bool) -> String {
    if enabled {
        format!("\u{1b}[{code}m{value}\u{1b}[0m")
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paints_only_when_enabled() {
        assert_eq!(paint("x", "31", true), "\u{1b}[31mx\u{1b}[0m");
        assert_eq!(paint("x", "31", false), "x");
    }
}
