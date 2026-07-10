//! User configuration.
//!
//! The config file is TOML (comments allowed, friendly to hand-editing) and
//! lives at [`crate::paths::config_file`]. Loading is tolerant: a missing file
//! yields [`Config::default`], so a fresh install Just Works.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

/// Top-level configuration. `#[serde(default)]` means any missing key falls back
/// to its `Default`, so adding fields never breaks existing config files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Kept for backwards compatibility with the starter template commands.
    pub greeting_name: String,
    /// OpenRouter provider settings. Secrets are referenced by env var name.
    pub openrouter: OpenRouterConfig,
    /// Named reusable proxy setups.
    pub setups: BTreeMap<String, ProxySetup>,
    /// Setup opened by default in the TUI and `serve` command.
    pub default_setup: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenRouterConfig {
    /// Environment variable containing the OpenRouter API key.
    pub api_key_env: String,
    /// OpenRouter API base URL. Override only for tests or compatible gateways.
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxySetup {
    pub provider: ProviderKind,
    pub model: String,
    /// Local OpenAI-compatible base URL listens here; aliases are exposed as model IDs.
    pub listen: String,
    pub aliases: Vec<AliasConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    #[default]
    OpenRouter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AliasConfig {
    pub name: String,
}

impl Default for Config {
    fn default() -> Self {
        let mut setups = BTreeMap::new();
        setups.insert("default".to_string(), ProxySetup::default());
        Self {
            greeting_name: "world".to_string(),
            openrouter: OpenRouterConfig::default(),
            setups,
            default_setup: "default".to_string(),
        }
    }
}

impl Default for OpenRouterConfig {
    fn default() -> Self {
        Self {
            api_key_env: "OPENROUTER_API_KEY".to_string(),
            base_url: "https://openrouter.ai/api/v1".to_string(),
        }
    }
}

impl Default for ProxySetup {
    fn default() -> Self {
        Self {
            provider: ProviderKind::OpenRouter,
            model: "qwen/qwen3.6-27b".to_string(),
            listen: "127.0.0.1:7101".to_string(),
            aliases: vec![
                AliasConfig {
                    name: "opencode".to_string(),
                },
                AliasConfig {
                    name: "cockpit".to_string(),
                },
            ],
        }
    }
}

impl Default for AliasConfig {
    fn default() -> Self {
        Self {
            name: "harness".to_string(),
        }
    }
}

impl Config {
    /// Load config from disk, returning defaults if the file does not exist.
    pub fn load() -> Result<Self> {
        let path = crate::paths::config_file()?;
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("parsing config file `{}`", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading config file `{}`", path.display())),
        }
    }

    pub fn active_setup(&self) -> Result<(&str, &ProxySetup)> {
        self.setups
            .get_key_value(&self.default_setup)
            .map(|(name, setup)| (name.as_str(), setup))
            .or_else(|| {
                self.setups
                    .iter()
                    .next()
                    .map(|(name, setup)| (name.as_str(), setup))
            })
            .context("config has no proxy setups")
    }

    pub fn validate_setup(setup: &ProxySetup) -> Result<()> {
        if setup.model.trim().is_empty() {
            bail!("upstream model cannot be empty");
        }
        let addr = setup
            .listen
            .parse::<SocketAddr>()
            .with_context(|| format!("parsing listen address `{}`", setup.listen))?;
        if !addr.ip().is_loopback() {
            bail!("listen address `{}` must use a loopback IP", setup.listen);
        }
        if setup.aliases.is_empty() {
            bail!("at least one harness alias is required");
        }
        let mut names = BTreeSet::new();
        for alias in &setup.aliases {
            if alias.name.trim().is_empty() {
                bail!("alias name cannot be empty");
            }
            if !names.insert(alias.name.clone()) {
                bail!("duplicate alias name `{}`", alias.name);
            }
        }
        Ok(())
    }

    /// Write config to disk, creating the config directory if needed.
    pub fn save(&self) -> Result<()> {
        let (path, file) = self.write_temp()?;
        file.persist(&path)
            .map_err(|err| err.error)
            .with_context(|| format!("moving temporary config file to `{}`", path.display()))?;
        sync_parent_dir(&path)?;
        Ok(())
    }

    /// Write config only if no config file exists yet.
    pub fn save_new(&self) -> Result<bool> {
        let path = crate::paths::config_file()?;
        if path
            .try_exists()
            .with_context(|| format!("checking whether config file `{}` exists", path.display()))?
        {
            return Ok(false);
        }

        let (path, file) = self.write_temp()?;
        match file.persist_noclobber(&path) {
            Ok(_) => {
                sync_parent_dir(&path)?;
                Ok(true)
            }
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(err) => Err(err.error)
                .with_context(|| format!("moving temporary config file to `{}`", path.display())),
        }
    }

    fn write_temp(&self) -> Result<(std::path::PathBuf, NamedTempFile)> {
        let dir = crate::paths::config_dir()?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating config directory `{}`", dir.display()))?;
        let path = crate::paths::config_file()?;
        let text = toml::to_string_pretty(self).context("serializing config")?;
        let mut file = NamedTempFile::new_in(&dir)
            .with_context(|| format!("creating temporary config file in `{}`", dir.display()))?;
        file.write_all(text.as_bytes())
            .with_context(|| format!("writing temporary config file for `{}`", path.display()))?;
        file.as_file()
            .sync_all()
            .with_context(|| format!("syncing temporary config file for `{}`", path.display()))?;
        Ok((path, file))
    }
}

#[cfg(unix)]
fn sync_parent_dir(path: &std::path::Path) -> Result<()> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    std::fs::File::open(dir)
        .and_then(|dir_file| dir_file.sync_all())
        .with_context(|| format!("syncing config directory `{}`", dir.display()))
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let cfg = Config::default();
        let text = toml::to_string_pretty(&cfg).expect("serialize");
        let back: Config = toml::from_str(&text).expect("deserialize");
        assert_eq!(cfg, back);
    }

    #[test]
    fn empty_file_is_default() {
        let cfg: Config = toml::from_str("").expect("empty toml is valid");
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn ignores_unknown_fields() {
        let cfg: Config =
            toml::from_str("greeting_name = \"Ada\"\nfuture_setting = true\n").expect("parse");
        assert_eq!(cfg.greeting_name, "Ada");
    }

    #[test]
    fn validates_listen_address() {
        let setup = ProxySetup {
            listen: "not an address".to_string(),
            ..ProxySetup::default()
        };
        assert!(Config::validate_setup(&setup).is_err());
    }

    #[test]
    fn rejects_duplicate_alias_names() {
        let setup = ProxySetup {
            aliases: vec![
                AliasConfig {
                    name: "same".to_string(),
                },
                AliasConfig {
                    name: "same".to_string(),
                },
            ],
            ..ProxySetup::default()
        };
        assert!(Config::validate_setup(&setup).is_err());
    }

    #[test]
    fn rejects_non_loopback_listeners() {
        let setup = ProxySetup {
            listen: "0.0.0.0:7101".to_string(),
            ..ProxySetup::default()
        };
        assert!(Config::validate_setup(&setup).is_err());
    }
}
