//! Specifications shared between the CLI and the core.

use std::str::FromStr;

use clap::ValueEnum;
use tailf_r_error::TailError;

/// `-n` argument: `N` / `-N` = last N lines, `+N` = start at line N.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinesSpec {
    Last(usize),
    FromLine(usize),
}

impl FromStr for LinesSpec {
    type Err = TailError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        let bad = || TailError::InvalidLines(s.to_owned());
        if let Some(rest) = t.strip_prefix('+') {
            rest.parse::<usize>()
                .map(|n| LinesSpec::FromLine(n.max(1)))
                .map_err(|_| bad())
        } else {
            t.strip_prefix('-')
                .unwrap_or(t)
                .parse::<usize>()
                .map(LinesSpec::Last)
                .map_err(|_| bad())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Backend {
    /// Use the local LLM if one answers, otherwise the on-device model
    Auto,
    /// On-device statistical line model only (instant, no GPU)
    Markov,
    /// Require a local Ollama server
    Ollama,
    /// No predictions at all: a plain tail
    None,
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_spec_parses_like_tail() {
        assert_eq!("10".parse::<LinesSpec>().unwrap(), LinesSpec::Last(10));
        assert_eq!("-3".parse::<LinesSpec>().unwrap(), LinesSpec::Last(3));
        assert_eq!("+1".parse::<LinesSpec>().unwrap(), LinesSpec::FromLine(1));
        assert_eq!("+0".parse::<LinesSpec>().unwrap(), LinesSpec::FromLine(1));
        assert!("x".parse::<LinesSpec>().is_err());
    }
}
