//! Loads and checks `cabin.toml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "cabin.toml";

/// VM sizes are rounded up to a multiple of this.
const RAM_STEP_MB: u32 = 128;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub vm: Vm,
    #[serde(default)]
    pub apps: BTreeMap<String, App>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Vm {
    pub cores: u32,
    pub build_cores: u32,
    pub base_mb: u32,
    pub build_mb: u32,
    pub disk_gb: u32,
    pub width: u32,
    pub height: u32,
}

/// An app to test. Its source is either a GitHub repo or a local folder.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub repo: Option<String>,
    pub path: Option<PathBuf>,
    pub app_mb: u32,
    pub build: String,
    pub files: Vec<String>,
    pub run: String,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    pub fn load(home: &Path) -> Result<Self> {
        let file = home.join(FILE_NAME);
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        Self::parse(&text).with_context(|| format!("{} is not valid", file.display()))
    }

    /// RAM for the VM when it runs this app: Debian plus the app, rounded up.
    pub fn ram_for(&self, app: &App) -> u32 {
        (self.vm.base_mb + app.app_mb).next_multiple_of(RAM_STEP_MB)
    }

    fn validate(&self) -> Result<()> {
        let vm = &self.vm;
        for cores in [vm.cores, vm.build_cores] {
            ensure!((1..=64).contains(&cores), "cores must be 1 to 64");
        }
        ensure!(
            (128..=65536).contains(&vm.base_mb),
            "vm.base_mb must be 128 to 65536"
        );
        ensure!(
            (1024..=65536).contains(&vm.build_mb),
            "vm.build_mb must be 1024 to 65536"
        );
        ensure!(
            (640..=3840).contains(&vm.width) && (480..=2160).contains(&vm.height),
            "the screen must be between 640x480 and 3840x2160"
        );
        ensure!(
            (8..=500).contains(&vm.disk_gb),
            "vm.disk_gb must be 8 to 500"
        );
        for (name, app) in &self.apps {
            ensure!(
                !name.is_empty()
                    && !name.starts_with('-')
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "app name {name:?} may only use a-z, 0-9 and dashes"
            );
            ensure!(
                app.repo.is_some() != app.path.is_some(),
                "app {name} needs either repo or path, not both"
            );
            ensure!(app.app_mb <= 65536, "app {name}: app_mb is too large");
        }
        Ok(())
    }
}

/// Changes one number in `cabin.toml` and keeps its comments.
pub fn set_number(home: &Path, keys: &[&str], value: u32) -> Result<Config> {
    let file = home.join(FILE_NAME);
    let text = replace_number(&std::fs::read_to_string(&file)?, keys, value)?;
    let config = Config::parse(&text)?;
    std::fs::write(file, text)?;
    Ok(config)
}

fn replace_number(text: &str, keys: &[&str], value: u32) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let mut item = doc.as_item_mut();
    for key in keys {
        item = item
            .get_mut(key)
            .with_context(|| format!("{key} is not in {FILE_NAME}"))?;
    }
    let old = item.as_value_mut().context("not a number")?;
    let decor = old.decor().clone();
    *old = i64::from(value).into();
    *old.decor_mut() = decor;
    Ok(doc.to_string())
}

/// Finds the closest folder at or above `start` that holds `cabin.toml`.
pub fn find_home(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(FILE_NAME).is_file())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = include_str!("../../../cabin.toml");

    #[test]
    fn shipped_config_is_valid() {
        let config = Config::parse(REAL).unwrap();
        assert_eq!(config.apps.len(), 4);
        assert_eq!(config.ram_for(&config.apps["juxable"]), 768);
    }

    #[test]
    fn rejects_bad_values() {
        for (from, to) in [
            ("cores = 2", "cores = 0"),
            ("width = 1280", "width = 10"),
            ("[apps.juxable]", "[apps.\"../juxable\"]"),
            ("[apps.juxable]", "[apps.juxable]\nrepo = 'x'"),
            ("cores = 2", "coers = 2"),
        ] {
            let text = REAL.replacen(from, to, 1);
            assert_ne!(text, REAL, "{from} is not in cabin.toml");
            assert!(Config::parse(&text).is_err(), "{to} should be rejected");
        }
    }

    #[test]
    fn changing_a_number_keeps_the_rest() {
        let text = replace_number(REAL, &["apps", "juxable", "app_mb"], 451).unwrap();
        assert_eq!(text, REAL.replacen("app_mb = 450", "app_mb = 451", 1));
        let text = replace_number(REAL, &["vm", "base_mb"], 301).unwrap();
        assert_eq!(text, REAL.replacen("base_mb = 300", "base_mb = 301", 1));
        assert!(replace_number(REAL, &["vm", "nothing"], 1).is_err());
    }

    #[test]
    fn finds_home_from_a_subfolder() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let home = find_home(&here.join("src")).unwrap();
        assert_eq!(home, here.parent().unwrap().parent().unwrap());
    }
}
