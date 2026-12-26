use serde::Serialize;
use std::{collections::BTreeMap, path::PathBuf};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

pub struct Settings {
    pub directory: PathBuf,
    pub device_id: String,
    pub max_bytes: u64,
    pub level: Level,
    pub modules: BTreeMap<String, Level>,
    pub stderr: bool,
}
