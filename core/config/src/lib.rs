//! Strict schema parsing. Platform checks and tool resolution happen after parsing.
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};

#[derive(Debug, thiserror::Error)]
#[error("Invalid configuration at {0}")]
pub struct ConfigError(pub String);

macro_rules! table {
    ($name:ident { $($(#[$attr:meta])* $key:ident: $ty:ty),* $(,)? }) => {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$attr])* pub $key: $ty),* }
    }
}

table!(Config {
    schema_version: u32,
    device: Device,
    logging: Logging,
    #[serde(default)]
    platform: Platform,
    scheduler: Scheduler,
    #[serde(default)]
    modules: Modules,
});
table!(CommandProfile{
    executable: PathBuf,
    working_directory: PathBuf,
    #[serde(default)] args: Vec<String>,
    #[serde(default)] timeout_secs: u64,
});
table!(Device { id: String });
table!(Logging {
    directory: PathBuf,
    level: Level,
    stderr: bool,
    #[serde(default)] modules: BTreeMap<String, Level>,
    rotation: Rotation,
});
table!(Rotation {
    interval: Interval,
    max_file_size_mb: u64
});
table!(Scheduler {
    max_concurrent_tasks: usize,
    queue_capacity: usize,
    queue_timeout_secs: u64,
    idle_timeout_secs: u64,
    task_timeout_secs: u64,
});

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Platform {
    pub desktop: Desktop,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Desktop {
    pub backend: Backend,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Modules {
    pub common: Common,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Common {
    pub enabled: bool,
    pub functions: Vec<String>,
    pub desktop_programs: Vec<PathBuf>,
    pub isolated_desktop: bool,
    pub isolated_terminal: bool,
    pub terminal_shells: BTreeMap<String, PathBuf>,
    pub terminal_path: Vec<PathBuf>,
    pub commands: BTreeMap<String, CommandProfile>,
    pub applications: BTreeMap<String, CommandProfile>,
    pub workspace_root: Option<PathBuf>,
    pub read_roots: Vec<PathBuf>,
    pub max_read_bytes: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interval {
    Daily,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Default, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Auto,
    Windows,
    X11,
    Wayland,
    None,
}

impl Config {
    pub fn parse(input: &str) -> Result<Self, ConfigError> {
        // Parser diagnostics can contain sensitive values. Only expose offsets.
        let cfg: Self = toml::from_str(input).map_err(|e: toml::de::Error| {
            let offset = e.span().map_or(0, |s| s.start.min(input.len()));
            let line = input.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1;
            ConfigError(format!("line {line} (byte {offset})"))
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let require = |ok: bool, key: &str| {
            if ok {
                Ok(())
            } else {
                Err(ConfigError(key.to_owned()))
            }
        };
        require(self.schema_version == 1, "schema_version")?;
        let id = &self.device.id;
        require(
            (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "device.id",
        )?;
        require(self.logging.directory.is_absolute(), "logging.directory")?;
        require(
            (1..=u64::MAX / 1_048_576).contains(&self.logging.rotation.max_file_size_mb),
            "logging.rotation.max_file_size_mb",
        )?;
        for name in self.logging.modules.keys() {
            require(
                matches!(
                    name.as_str(),
                    "server"
                        | "common"
                        | "router"
                        | "permission"
                        | "platform"
                        | "config"
                        | "logging"
                        | "registry"
                ),
                "logging.modules",
            )?;
        }
        let s = &self.scheduler;
        require(s.max_concurrent_tasks > 0, "scheduler.max_concurrent_tasks")?;
        require(s.queue_capacity > 0, "scheduler.queue_capacity")?;
        for (value, key) in [
            (s.queue_timeout_secs, "scheduler.queue_timeout_secs"),
            (s.idle_timeout_secs, "scheduler.idle_timeout_secs"),
            (s.task_timeout_secs, "scheduler.task_timeout_secs"),
        ] {
            require(
                value > 0
                    && std::time::Instant::now()
                        .checked_add(std::time::Duration::from_secs(value))
                        .is_some(),
                key,
            )?;
        }
        let c = &self.modules.common;
        require(
            c.desktop_programs.len() <= 64
                && c.desktop_programs.iter().all(|p| {
                    p.is_absolute()
                        && p.file_name().is_some()
                        && !p
                            .components()
                            .any(|v| matches!(v, std::path::Component::ParentDir))
                }),
            "modules.common.desktop_programs",
        )?;
        require(
            c.commands.len() + c.applications.len() <= 64
                && c.commands.keys().all(|k| !c.applications.contains_key(k))
                && c.commands.iter().chain(&c.applications).all(|(name, p)| {
                    !name.is_empty()
                        && name.len() <= 64
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                        && p.executable.is_absolute()
                        && p.executable.file_name().is_some()
                        && p.working_directory.is_absolute()
                        && p.args.len() <= 64
                        && p.args.iter().all(|s| s.len() <= 4096 && !s.contains('\0'))
                        && if c.applications.contains_key(name) {
                            p.timeout_secs == 0
                        } else {
                            (1..=120).contains(&p.timeout_secs)
                        }
                }),
            "modules.common.commands",
        )?;
        require(
            c.terminal_path.len() <= 32
                && c.terminal_path.iter().all(|p| p.is_absolute())
                && c.terminal_shells.iter().all(|(k, p)| {
                    p.is_absolute()
                        && p.file_name().is_some()
                        && if cfg!(windows) {
                            matches!(k.as_str(), "cmd" | "powershell" | "pwsh")
                        } else {
                            matches!(k.as_str(), "sh" | "bash" | "dash")
                        }
                }),
            "modules.common.terminal_shells",
        )?;
        let mut names = HashSet::new();
        for name in &c.functions {
            require(
                !name.contains('*') && names.insert(name.as_str()),
                "modules.common.functions",
            )?;
        }
        require(
            c.workspace_root
                .as_ref()
                .is_none_or(|p| p.is_absolute() && p.parent().is_some()),
            "modules.common.workspace_root",
        )?;
        require(c.max_read_bytes != Some(0), "modules.common.max_read_bytes")?;
        if c.enabled && names.contains("filesystem.file.read") {
            require(c.max_read_bytes.is_some(), "modules.common.max_read_bytes")?;
            require(
                !c.read_roots.is_empty() && c.read_roots.iter().all(|r| r.is_absolute()),
                "modules.common.read_roots",
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    const EXAMPLE: &str = include_str!("../../../examples/windows.toml");
    #[cfg(not(windows))]
    const EXAMPLE: &str = include_str!("../../../config.toml");

    #[test]
    fn concurrent_slots_are_explicit() {
        assert_eq!(
            Config::parse(EXAMPLE)
                .unwrap()
                .scheduler
                .max_concurrent_tasks,
            1
        );
        let edited = EXAMPLE.replace("max_concurrent_tasks = 1", "max_concurrent_tasks = 3");
        assert_eq!(
            Config::parse(&edited)
                .unwrap()
                .scheduler
                .max_concurrent_tasks,
            3
        );
    }
    #[test]
    fn native_example_and_default_deny() {
        assert!(Config::parse(EXAMPLE).unwrap().modules.common.enabled);
        let input = EXAMPLE.split("[modules.common]").next().unwrap();
        let input = input
            .lines()
            .filter(|s| !s.starts_with("backend"))
            .collect::<Vec<_>>()
            .join("\n");
        let cfg = Config::parse(&input).unwrap();
        assert!(!cfg.modules.common.enabled);
        assert_eq!(cfg.platform.desktop.backend, Backend::Auto);
    }

    #[test]
    fn invalid_fields_are_rejected_without_echoing_values() {
        for (from, to) in [
            ("schema_version = 1", "schema_version = 2"),
            ("queue_capacity = 16", "queue_capacity = 0"),
            ("max_concurrent_tasks = 1", "max_concurrent_tasks = 0"),
            ("idle_timeout_secs = 300", "idle_timeout_secs = 0"),
            ("max_read_bytes = 1048576", "max_read_bytes = 0"),
            ("filesystem.file.read", "*"),
            (
                "filesystem.file.read",
                "filesystem.file.read\", \"filesystem.file.read",
            ),
            ("[modules.common]", "[modules.future]"),
            ("backend = ", "backend = \"secret\" #"),
            ("enabled = true", "token = \"secret\""),
            ("level = \"info\"", "level = \"off\""),
        ] {
            let err = Config::parse(&EXAMPLE.replace(from, to)).unwrap_err();
            assert!(!err.to_string().contains("secret"));
        }
    }
}
