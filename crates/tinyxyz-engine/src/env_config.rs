//! Zero-`unsafe` environment + `.env` loader.
//!
//! Reads process environment variables and fills missing keys from a local `.env` file
//! (never overriding already-exported shell variables and never calling `unsafe env::set_var`).

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tinyxyz::client::TinyClient;
use tinyxyz::errors::TinyError;

#[derive(Debug, Clone, Default)]
pub struct EnvConfig {
    vars: HashMap<String, String>,
    loaded_dotenv: bool,
}

impl EnvConfig {
    /// Loads process env vars overlaid with `.env` in the current working directory (if present).
    pub fn load() -> Self {
        Self::load_from_path(Path::new(".env"))
    }

    pub fn load_from_path(path: &Path) -> Self {
        let mut vars: HashMap<String, String> = env::vars().collect();
        let mut loaded_dotenv = false;
        if let Ok(contents) = fs::read_to_string(path) {
            loaded_dotenv = true;
            for raw_line in contents.lines() {
                let line = raw_line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let line = line.strip_prefix("export ").unwrap_or(line).trim();
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                let key = k.trim();
                if key.is_empty() || vars.contains_key(key) {
                    continue;
                }
                let val = unquote(v.trim());
                if !val.is_empty() {
                    vars.insert(key.to_string(), val);
                }
            }
        }
        Self {
            vars,
            loaded_dotenv,
        }
    }

    pub fn loaded_dotenv(&self) -> bool {
        self.loaded_dotenv
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
    }

    pub fn pyth_token(&self) -> Option<String> {
        self.get("PYTH_HERMES_TOKEN").map(ToString::to_string)
    }

    pub fn has_read_creds(&self) -> bool {
        self.get("TINY_ADDRESS").is_some()
            && self.get("TINY_API_KEY").is_some()
            && self.get("TINY_SECRET").is_some()
    }

    pub fn has_signing_creds(&self) -> bool {
        self.has_read_creds()
            && self.get("TINY_SIGNER_KEY").is_some()
            && self.get("TINY_WALLET").is_some()
    }

    pub fn build_tiny_client(&self) -> Result<Arc<TinyClient>, TinyError> {
        TinyClient::new(
            self.get("TINY_ADDRESS").map(ToString::to_string),
            self.get("TINY_API_KEY").map(ToString::to_string),
            self.get("TINY_SECRET").map(ToString::to_string),
            self.get("TINY_SIGNER_KEY").map(ToString::to_string),
            self.get("TINY_WALLET").map(ToString::to_string),
        )
    }
}

fn unquote(s: &str) -> String {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.split('#').next().unwrap_or("").trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquote_strips_matching_quotes_only() {
        assert_eq!(unquote("\"abc\""), "abc");
        assert_eq!(unquote("'xyz'"), "xyz");
        assert_eq!(unquote("plain"), "plain");
    }
}
