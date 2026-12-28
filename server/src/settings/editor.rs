//! The desktop editor uses the server's parser and a small set of editable keys.
//! It never launches the service or accepts changes over MCP.
use mcp_config::{Backend, Config};
use mcp_registry::Operation;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table, Value, value};
type Result<T> = std::result::Result<T, String>;

pub const READ: &str = "filesystem.file.read";
pub const SCREEN: &str = "desktop.screen.capture";
pub fn tools() -> impl Iterator<Item = &'static str> {
    [READ, SCREEN]
        .into_iter()
        .chain(Operation::ALL.iter().map(|o| &o.id()["common.".len()..]))
}
pub fn operation(name: &str) -> Option<Operation> {
    Operation::ALL
        .iter()
        .copied()
        .find(|op| &op.id()["common.".len()..] == name)
}

#[derive(Clone, PartialEq, Eq)]
pub struct Form {
    pub device: String,
    pub common: bool,
    pub functions: BTreeSet<String>,
    pub limits: [String; 5],
    pub level: String,
    pub backend: String,
    pub workspace: String,
    pub roots: String,
    pub max_read: String,
    pub programs: String,
    pub desktop: bool,
    pub terminal: bool,
    pub shells: BTreeMap<String, String>,
}
pub const LIMITS: [(&str, &str); 5] = [
    ("max_concurrent_tasks", "同時執行任務數"),
    ("queue_capacity", "排隊容量"),
    ("queue_timeout_secs", "排隊逾時（秒）"),
    ("idle_timeout_secs", "閒置逾時（秒）"),
    ("task_timeout_secs", "任務時限（秒）"),
];
#[cfg(windows)]
pub const SHELLS: [&str; 3] = ["cmd", "powershell", "pwsh"];
#[cfg(target_os = "linux")]
pub const SHELLS: [&str; 3] = ["sh", "bash", "dash"];

fn lines(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}
impl Form {
    fn from(cfg: &Config) -> Self {
        let c = &cfg.modules.common;
        let s = &cfg.scheduler;
        Self {
            device: cfg.device.id.clone(),
            common: c.enabled,
            functions: c.functions.iter().cloned().collect(),
            limits: [
                s.max_concurrent_tasks.to_string(),
                s.queue_capacity.to_string(),
                s.queue_timeout_secs.to_string(),
                s.idle_timeout_secs.to_string(),
                s.task_timeout_secs.to_string(),
            ],
            level: format!("{:?}", cfg.logging.level).to_lowercase(),
            backend: format!("{:?}", cfg.platform.desktop.backend).to_lowercase(),
            workspace: c
                .workspace_root
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            roots: lines(&c.read_roots),
            max_read: c.max_read_bytes.map(|v| v.to_string()).unwrap_or_default(),
            programs: lines(&c.desktop_programs),
            desktop: c.isolated_desktop,
            terminal: c.isolated_terminal,
            shells: SHELLS
                .into_iter()
                .map(|k| {
                    (
                        k.into(),
                        c.terminal_shells
                            .get(k)
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    )
                })
                .collect(),
        }
    }
    pub fn risks(&self) -> bool {
        self.common
            && self
                .functions
                .iter()
                .any(|name| operation(name).is_some_and(|op| op.terminal() || op.mutates()))
    }
}

pub struct Editor {
    pub path: PathBuf,
    source: String,
    original: Form,
    pub draft: Form,
}
fn checked_open(path: &Path, write: bool) -> Result<File> {
    let denied = "請選擇一般 TOML 檔案，不支援連結或特殊檔案";
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
    {
        return Err(denied.into());
    }
    for p in path.ancestors() {
        let m = p.symlink_metadata().map_err(|_| "找不到設定檔或無法存取")?;
        if m.is_symlink() || (p == path && !m.is_file()) {
            return Err(denied.into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0
            {
                return Err(denied.into());
            }
        }
    }
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    let file = options
        .open(path)
        .map_err(|_| "無法開啟，請確認帳號權限和檔案是否被占用")?;
    let m = file.metadata().map_err(|_| denied)?;
    if !m.is_file() {
        return Err(denied.into());
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return Err(denied.into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::*;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle belongs to this open file and info is writable.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(denied.into());
        }
    }
    Ok(file)
}

fn contents(file: &mut File) -> Result<String> {
    let mut s = String::new();
    file.read_to_string(&mut s)
        .map_err(|_| "無法讀取 UTF-8 設定檔")?;
    Ok(s)
}
fn allowed_location(cfg: &Config, path: &Path) -> Result<()> {
    let logs = &cfg.logging.directory;
    let denied = "設定檔不可放在受保護的日誌目錄中";
    if path.starts_with(logs) {
        return Err(denied.into());
    }
    match logs.canonicalize() {
        Ok(root) if path.canonicalize().map_err(|_| denied)?.starts_with(&root) => {
            Err(denied.into())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("無法確認日誌目錄的位置".into()),
    }
}
fn parse(s: &str) -> Result<Config> {
    Config::parse(s).map_err(|e| format!("設定有誤，請檢查 {}", e.0))
}
fn validate(s: &str) -> Result<Config> {
    let cfg = parse(s)?;
    let c = &cfg.modules.common;
    for name in &c.functions {
        if !tools().any(|x| x == name) {
            return Err("權限清單含未註冊的工具".into());
        }
        if !c.enabled {
            continue;
        }
        let Some(op) = operation(name) else { continue };
        if op == Operation::ApplyChanges
            && !c.functions.iter().any(|f| f == "filesystem.file.replace")
        {
            return Err("批次修改需同時啟用 filesystem.file.replace".into());
        }
        if op.workspace() && c.workspace_root.is_none() {
            return Err("請先在「路徑與隔離」指定工作區".into());
        }
        if op.terminal() && (!c.isolated_terminal || c.terminal_shells.is_empty()) {
            return Err("請先設定 Shell 執行檔，並確認終端機環境已隔離".into());
        }
        if matches!(op, Operation::Launch | Operation::Status)
            && (!c.isolated_desktop || c.applications.is_empty())
        {
            return Err("請先在 TOML 設定應用程式 profiles 並確認桌面隔離".into());
        }
        if op == Operation::Run && c.commands.is_empty() {
            return Err("請先在 TOML 設定固定指令 profiles".into());
        }
        if !op.workspace()
            && !op.process()
            && op.mutates()
            && cfg.platform.desktop.backend != Backend::None
            && (!c.isolated_desktop || c.desktop_programs.is_empty())
        {
            return Err("請先設定允許操作的程式並確認桌面隔離".into());
        }
    }
    if let Some(work) = &c.workspace_root {
        let logs = &cfg.logging.directory;
        if work.starts_with(logs)
            || logs.starts_with(work)
            || (work.exists() && logs.exists() && mcp_permission::disjoint(work, logs).is_err())
        {
            return Err("工作區與日誌目錄必須分開".into());
        }
    }
    Ok(cfg)
}
fn change(doc: &mut DocumentMut, section: &[&str], key: &str, new: Option<Item>) -> Result<()> {
    let mut tab = doc.as_table_mut() as &mut dyn toml_edit::TableLike;
    for part in section {
        if !tab.contains_key(part) {
            tab.insert(part, Item::Table(Table::new()));
        }
        tab = tab
            .get_mut(part)
            .and_then(Item::as_table_like_mut)
            .ok_or("無法編輯此 TOML 區段")?;
    }
    if let Some(mut item) = new {
        if let Some(old) = tab.get(key).and_then(Item::as_value)
            && let Some(v) = item.as_value_mut()
        {
            *v.decor_mut() = old.decor().clone();
        }
        tab.insert(key, item);
    } else {
        tab.remove(key);
    }
    Ok(())
}
fn number(raw: &str, label: &str) -> Result<Item> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .map(value)
        .ok_or_else(|| format!("{label} 必須是正整數"))
}
fn array(items: &str) -> Item {
    value(
        items
            .lines()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect::<toml_edit::Array>(),
    )
}

impl Editor {
    pub fn load(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path).map_err(|_| "無效的設定檔路徑")?;
        let source = contents(&mut checked_open(&path, false)?)?;
        let cfg = parse(&source)?;
        allowed_location(&cfg, &path)?;
        let original = Form::from(&cfg);
        Ok(Self {
            path,
            source,
            draft: original.clone(),
            original,
        })
    }
    pub fn dirty(&self) -> bool {
        self.original != self.draft
    }
    pub fn reset(&mut self) {
        self.draft = self.original.clone()
    }
    pub fn render(&self) -> Result<String> {
        let mut doc = self
            .source
            .parse::<DocumentMut>()
            .map_err(|_| "無法保留原始 TOML 格式")?;
        let f = &self.draft;
        let old = &self.original;
        let common = &["modules", "common"];
        for (section, key, before, after) in [
            (&["device"][..], "id", &old.device, &f.device),
            (&["logging"], "level", &old.level, &f.level),
            (
                &["platform", "desktop"],
                "backend",
                &old.backend,
                &f.backend,
            ),
            (common, "workspace_root", &old.workspace, &f.workspace),
        ] {
            if before != after {
                change(
                    &mut doc,
                    section,
                    key,
                    if key == "workspace_root" && after.is_empty() {
                        None
                    } else {
                        Some(value(after.as_str()))
                    },
                )?;
            }
        }
        for (i, (key, label)) in LIMITS.iter().enumerate() {
            if old.limits[i] != f.limits[i] {
                change(
                    &mut doc,
                    &["scheduler"],
                    key,
                    Some(number(&f.limits[i], label)?),
                )?
            }
        }
        for (k, before, after) in [
            ("enabled", old.common, f.common),
            ("isolated_desktop", old.desktop, f.desktop),
            ("isolated_terminal", old.terminal, f.terminal),
        ] {
            if before != after {
                change(&mut doc, common, k, Some(value(after)))?
            }
        }
        if f.functions != old.functions {
            let mut a = doc
                .get("modules")
                .and_then(|t| t.get("common"))
                .and_then(|t| t.get("functions"))
                .and_then(Item::as_array)
                .cloned()
                .unwrap_or_default();
            a.retain(|v| v.as_str().is_some_and(|name| f.functions.contains(name)));
            for name in f.functions.difference(&old.functions) {
                a.push(Value::from(name.as_str()))
            }
            change(&mut doc, common, "functions", Some(value(a)))?;
        }
        if f.max_read != old.max_read {
            change(
                &mut doc,
                common,
                "max_read_bytes",
                if f.max_read.is_empty() {
                    None
                } else {
                    Some(number(&f.max_read, "讀取上限")?)
                },
            )?;
        }
        for (key, before, after) in [
            ("read_roots", &old.roots, &f.roots),
            ("desktop_programs", &old.programs, &f.programs),
        ] {
            if before != after {
                change(&mut doc, common, key, Some(array(after)))?
            }
        }
        for (k, p) in &f.shells {
            if old.shells.get(k) != Some(p) {
                change(
                    &mut doc,
                    &["modules", "common", "terminal_shells"],
                    k,
                    (!p.is_empty()).then(|| value(p.as_str())),
                )?
            }
        }
        let text = doc.to_string();
        validate(&text)?;
        Ok(text)
    }
    pub fn save(&mut self) -> Result<()> {
        let next = self.render()?;
        let cfg = parse(&next)?;
        allowed_location(&cfg, &self.path)?;
        let mut file = checked_open(&self.path, true)?;
        file.try_lock().map_err(|_| "另一個程序正在寫入此檔案")?;
        if contents(&mut file)? != self.source {
            return Err("設定檔已由其他程序變更，請重新載入".into());
        }
        // Write through this exact single-link handle to preserve owner, mode
        // and the Windows ACL. Restore the original on a reported I/O failure.
        let mut write = |s: &str| -> std::io::Result<()> {
            file.rewind()?;
            file.write_all(s.as_bytes())?;
            file.set_len(s.len() as u64)?;
            file.sync_all()
        };
        if write(&next).is_err() {
            write(&self.source).map_err(|_| "寫入及還原失敗，請立即檢查設定檔")?;
            return Err("儲存失敗，已還原原始內容".into());
        }
        self.source = next;
        self.original = Form::from(&cfg);
        self.reset();
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let dir = temp.path().display();
        let cfg = format!(
            r#"schema_version = 1
[device]
id = "fixture" # station
[logging]
directory = '{dir}/logs'
level = "info"
stderr = true
[logging.rotation]
interval = "daily"
max_file_size_mb = 100
[scheduler]
max_concurrent_tasks = 1
queue_capacity = 16
queue_timeout_secs = 120
idle_timeout_secs = 300
task_timeout_secs = 3600
[modules.common]
enabled = true
functions = ["filesystem.file.read"]
max_read_bytes = 512
read_roots = ['{dir}/project']
[modules.common.commands.check]
executable = '{dir}/fixture.exe'
working_directory = '{dir}/bin'
timeout_secs = 5
args = ["--example"]
"#
        );
        std::fs::write(&path, cfg).unwrap();
        (temp, path)
    }
    #[test]
    fn edit_reopen_preserves_comments_and_unrelated_profiles() {
        let (_d, p) = fixture();
        let mut e = Editor::load(&p).unwrap();
        assert_eq!(tools().count(), 54);
        e.draft.device = "office-2".into();
        e.draft.backend = "none".into();
        e.draft.limits[0] = "3".into();
        e.draft.functions.insert("system.command.run".into());
        e.save().unwrap();
        assert!(!e.dirty());
        let saved = Editor::load(&p).unwrap();
        assert_eq!(saved.draft.limits[0], "3");
        assert_eq!(saved.draft.device, "office-2");
        assert!(saved.source.contains("# station"));
        assert!(saved.source.contains("args = [\"--example\"]"));
        assert!(saved.draft.functions.contains("system.command.run"));
    }
    #[test]
    fn invalid_or_stale_edits_never_replace_the_source() {
        let (d, p) = fixture();
        let mut e = Editor::load(&p).unwrap();
        e.draft.limits[2] = "0".into();
        assert!(e.save().is_err());
        e.reset();
        e.draft.functions.insert("terminal.session.create".into());
        assert!(e.save().is_err());
        e.draft.workspace = d.path().join("work").display().to_string();
        e.draft.shells.insert(
            SHELLS[0].into(),
            d.path().join("shell").display().to_string(),
        );
        assert!(e.save().is_err());
        e.draft.terminal = true;
        assert!(e.render().is_ok());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), e.source);
        std::fs::write(&p, "# changed").unwrap();
        assert!(e.save().is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "# changed")
    }
    #[test]
    fn disabling_common_retains_permissions_and_honors_read_requirements_on_reenable() {
        let (_dir, path) = fixture();
        let mut e = Editor::load(&path).unwrap();
        e.draft.common = false;
        e.draft.roots.clear();
        e.save().unwrap();
        let mut e = Editor::load(&path).unwrap();
        assert!(!e.draft.common);
        assert!(e.draft.functions.contains(READ));
        e.draft.common = true;
        assert!(e.save().is_err());
        e.reset();
        assert!(!e.dirty());
        assert!(!e.draft.common);
    }
    #[test]
    fn an_exclusive_lock_blocks_another_writer() {
        let (_dir, path) = fixture();
        let mut e = Editor::load(&path).unwrap();
        let held = checked_open(&path, true).unwrap();
        held.try_lock().unwrap();
        e.draft.device = "new-id".into();
        assert!(e.save().is_err());
        drop(held);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), e.source);
        e.save().unwrap();
        assert_eq!(Editor::load(&path).unwrap().draft.device, "new-id");
    }
    #[test]
    fn refuses_log_tree_and_hard_links() {
        let (d, p) = fixture();
        let log = d.path().join("logs");
        std::fs::create_dir(&log).unwrap();
        let copy = log.join("another.toml");
        std::fs::copy(&p, &copy).unwrap();
        assert!(Editor::load(&copy).is_err());
        let alias = d.path().join("alias.toml");
        std::fs::hard_link(&p, &alias).unwrap();
        assert!(Editor::load(&alias).is_err());
    }
}
