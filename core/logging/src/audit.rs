use crate::{
    formatter,
    protection::{Source, Tree, check},
    rotation::Sink,
    *,
};
use std::sync::Mutex;
use time::OffsetDateTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    System,
    Tool,
    Audit,
    Error,
}

pub trait Journal: Send + Sync {
    /// A successful return acknowledges durable delivery, including for pre-execution events.
    fn record(&self, stream: Stream, record: Record) -> Result<()>;
}

struct State {
    sinks: [Sink; 4],
    failed: bool,
}
pub struct Logger {
    config: Settings,
    tree: Box<dyn Source>,
    state: Mutex<State>,
}

impl Logger {
    pub fn start(config: Settings) -> Result<Self> {
        harden_identity()?;
        check(formatter::valid_device(&config.device_id) && config.max_bytes > 0)?;
        let tree = Tree::new(config.directory.clone())?;
        Self::from_source(config, Box::new(tree))
    }

    // Private so production callers always pass through identity and protection checks.
    fn from_source(config: Settings, tree: Box<dyn Source>) -> Result<Self> {
        tree.verify()?;
        let day = OffsetDateTime::now_utc().date();
        let sinks = [
            Sink::open(tree.as_ref(), "system.log", day)?,
            Sink::open(tree.as_ref(), "tool.log", day)?,
            Sink::open(tree.as_ref(), "audit.log", day)?,
            Sink::open(tree.as_ref(), "error.log", day)?,
        ];
        let logger = Self {
            config,
            tree,
            state: Mutex::new(State {
                sinks,
                failed: false,
            }),
        };
        logger.record(Stream::Audit, Record::new(Event::Startup))?;
        logger.record(Stream::System, Record::new(Event::Startup))?;
        Ok(logger)
    }

    fn write(&self, stream: Stream, r: Record, level: Level, diagnostic: bool) -> Result<()> {
        let mut state = self.state.lock().map_err(|_| Unavailable)?;
        let result = (|| {
            let now = OffsetDateTime::now_utc();
            let line = |record: &Record, l| formatter::line(&self.config.device_id, l, record, now);
            self.tree.verify()?;
            let mut notices = Vec::new();
            for sink in &mut state.sinks {
                if let Some(event) =
                    sink.refresh(self.tree.as_ref(), now.date(), self.config.max_bytes)?
                {
                    if event == Event::RotationDue {
                        eprintln!("ROTATION_DUE {}", sink.name);
                    }
                    notices.push(Record::new(event));
                }
            }
            // Revalidate every handle and acknowledge recovery before accepting work.
            if state.failed {
                let bytes = line(&Record::new(Event::Recovery), Level::Info)?;
                for sink in &mut state.sinks {
                    sink.append(&bytes)?;
                }
            }
            for notice in notices {
                state.sinks[Stream::System as usize].append(&line(&notice, notice.level())?)?;
            }
            let bytes = line(&r, level)?;
            state.sinks[stream as usize].append(&bytes)?;
            if diagnostic && self.config.stderr {
                eprint!("{}", String::from_utf8_lossy(&bytes));
            }
            Ok(())
        })();
        state.failed = result.is_err();
        if state.failed {
            eprintln!("AUDIT_UNAVAILABLE");
        }
        result
    }

    pub fn diagnostic(&self, module: &str, level: Level, r: Record) -> Result<()> {
        if level
            < *self
                .config
                .modules
                .get(module)
                .unwrap_or(&self.config.level)
        {
            return Ok(());
        }
        self.write(Stream::System, r, level, true)
    }

    pub fn shutdown(&self) -> Result<()> {
        self.record(Stream::System, Record::new(Event::Shutdown))?;
        for sink in &self.state.lock().map_err(|_| Unavailable)?.sinks {
            sink.sync()?;
        }
        Ok(())
    }
}
impl Journal for Logger {
    fn record(&self, stream: Stream, r: Record) -> Result<()> {
        self.write(stream, r, r.level(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_owned_paths_fail_closed_without_creation_or_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let log = root.join("audit.log");
        std::fs::write(&log, "sentinel").unwrap();
        assert!(read_config(&log).is_err());
        assert!(
            Logger::start(Settings {
                directory: root.into(),
                device_id: "TEST".into(),
                max_bytes: 1,
                level: Level::Trace,
                modules: Default::default(),
                stderr: false
            })
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "sentinel");
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
    }
}

#[cfg(test)]
mod delivery {
    use super::*;
    use crate::protection::Identity;
    use std::{
        collections::HashMap,
        fs::File,
        io::{Read, Seek},
        sync::Arc,
    };

    struct Fixture {
        files: HashMap<String, (File, Identity)>,
        protected: bool,
    }
    #[derive(Clone)]
    struct Admin(Arc<Mutex<Fixture>>);
    impl Admin {
        fn new() -> Self {
            let mut files = HashMap::new();
            for (i, name) in ["system.log", "tool.log", "audit.log", "error.log"]
                .into_iter()
                .enumerate()
            {
                files.insert(
                    name.into(),
                    (tempfile::tempfile().unwrap(), Identity(1, i as u64)),
                );
            }
            Self(Arc::new(Mutex::new(Fixture {
                files,
                protected: true,
            })))
        }
        fn start(&self) -> Logger {
            Logger::from_source(
                Settings {
                    directory: Default::default(),
                    device_id: "FIXTURE".into(),
                    max_bytes: 1,
                    level: Level::Error,
                    modules: [("common".into(), Level::Trace)].into(),
                    stderr: false,
                },
                Box::new(self.clone()),
            )
            .unwrap()
        }
        fn read(&self, name: &str) -> Vec<serde_json::Value> {
            let mut f = self.file(name).unwrap().0;
            f.rewind().unwrap();
            let mut text = String::new();
            f.read_to_string(&mut text).unwrap();
            text.lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect()
        }
    }
    impl Source for Admin {
        fn verify(&self) -> Result<()> {
            check(self.0.lock().unwrap().protected)
        }
        fn file(&self, name: &str) -> Result<(File, Identity)> {
            let admin = self.0.lock().unwrap();
            let (file, id) = admin.files.get(name).ok_or(Unavailable)?;
            Ok((file.try_clone()?, *id))
        }
    }

    #[test]
    fn handover_preserves_history_and_recovery_requires_all_sinks() {
        let admin = Admin::new();
        let log = admin.start();
        let r = Record::new(Event::PreExecution);
        log.record(Stream::Audit, r).unwrap();
        log.diagnostic("router", Level::Trace, Record::new(Event::ProtocolRejected))
            .unwrap();
        log.diagnostic("common", Level::Trace, Record::new(Event::Platform))
            .unwrap();
        let old_lines = admin.read("audit.log");
        assert_eq!(old_lines.len(), 2);
        let mut original = admin
            .0
            .lock()
            .unwrap()
            .files
            .insert(
                "audit.log".into(),
                (tempfile::tempfile().unwrap(), Identity(1, 9)),
            )
            .unwrap()
            .0;
        log.record(
            Stream::Audit,
            Record {
                event: Event::Terminal,
                ..r
            },
        )
        .unwrap();
        assert_eq!(
            admin.read("audit.log")[0]["request_id"],
            r.request_id.to_string()
        );
        let mut text = String::new();
        original.rewind().unwrap();
        original.read_to_string(&mut text).unwrap();
        assert_eq!(text.lines().count(), 2);
        let system = admin.read("system.log");
        for e in ["ROTATION_DUE", "ROTATION_COMPLETE", "PLATFORM"] {
            assert!(system.iter().any(|v| v["event"] == e));
        }
        assert!(!system.iter().any(|v| v["event"] == "PROTOCOL_REJECTED"));
        admin.0.lock().unwrap().protected = false;
        assert!(log.record(Stream::Audit, r).is_err());
        assert_eq!(admin.read("audit.log").len(), 1);
        admin.0.lock().unwrap().protected = true;
        log.record(Stream::Audit, r).unwrap();
        for stream in ["audit.log", "system.log", "tool.log", "error.log"] {
            assert!(admin.read(stream).iter().any(|v| v["event"] == "RECOVERY"));
        }
        log.shutdown().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn full_device_never_acknowledges_startup() {
        let admin = Admin::new();
        let full = File::options().write(true).open("/dev/full").unwrap();
        admin
            .0
            .lock()
            .unwrap()
            .files
            .get_mut("audit.log")
            .unwrap()
            .0 = full;
        let settings = Settings {
            directory: Default::default(),
            device_id: "TEST".into(),
            max_bytes: 100,
            level: Level::Info,
            modules: Default::default(),
            stderr: false,
        };
        assert!(Logger::from_source(settings, Box::new(admin)).is_err());
    }
}

#[cfg(test)]
mod deployment {
    use super::*;
    use crate::protection::Identity;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::{fs::File, path::PathBuf};

    struct Storage {
        tree: Tree,
        full: Arc<AtomicBool>,
    }

    impl Source for Storage {
        fn verify(&self) -> Result<()> {
            self.tree.verify()
        }

        fn file(&self, name: &str) -> Result<(File, Identity)> {
            if name == "audit.log" && self.full.load(Ordering::SeqCst) {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
            }
            self.tree.file(name)
        }
    }

    #[test]
    #[ignore = "requires isolated, protected logs and shadow siblings under the service identity"]
    fn deployed_identity_date_and_storage_faults() {
        harden_identity().unwrap();
        let fixture = PathBuf::from(std::env::var_os("SUSTAINER_TEST_LOG_ROOT").unwrap());
        assert_eq!(fixture.file_name().unwrap(), "logs");
        let shadow = fixture.with_file_name("shadow");
        let mut tree = Tree::new(fixture.clone()).unwrap();
        let other = Tree::new(shadow).unwrap();
        let original = Tree::new(fixture.clone()).unwrap();
        let before = other.file("audit.log").unwrap().0.metadata().unwrap().len();

        tree.check_substitution(&other);

        let today = time::OffsetDateTime::now_utc().date();
        let tomorrow = today.next_day().unwrap();
        let mut sink = Sink::open(&tree, "system.log", today).unwrap();
        assert_eq!(
            sink.refresh(&tree, tomorrow, u64::MAX).unwrap(),
            Some(Event::RotationDue)
        );
        assert_eq!(sink.refresh(&tree, tomorrow, u64::MAX).unwrap(), None);
        drop(sink);

        let full = Arc::new(AtomicBool::new(false));
        let service = Logger::from_source(
            Settings {
                directory: fixture,
                device_id: "TEST".into(),
                max_bytes: u64::MAX,
                level: Level::Error,
                modules: Default::default(),
                stderr: false,
            },
            Box::new(Storage {
                tree,
                full: full.clone(),
            }),
        )
        .unwrap();
        let attempt = || service.record(Stream::Audit, Record::new(Event::PreExecution));
        full.store(true, Ordering::SeqCst);
        assert!(attempt().is_err());
        full.store(false, Ordering::SeqCst);
        attempt().unwrap();
        service.shutdown().unwrap();
        original.verify().unwrap();
        assert_eq!(
            other.file("audit.log").unwrap().0.metadata().unwrap().len(),
            before
        );
    }
}
