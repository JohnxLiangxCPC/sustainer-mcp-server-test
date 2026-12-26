//! The same strict input contracts drive discovery and invocation.
mod operation;
pub use operation::Operation;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    File,
    Screen,
    Operation(Operation),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: &'static str,
    pub description: &'static str,
    pub input: Input,
    pub output_schema: Value,
    pub read_only: bool,
    pub timeout: Duration,
}

impl ToolSpec {
    pub fn name(&self) -> String {
        self.id.replace('.', "__")
    }

    pub fn input_schema(&self) -> Value {
        let mut schema = json!({
            "type":"object","additionalProperties":false,
            "properties":{"task_id":{"type":"string","format":"uuid"}},
            "required":["task_id"]
        });
        if self.input == Input::File {
            schema["properties"]["path"] = json!({"type":"string","minLength":1});
            schema["properties"]["root_index"] = json!({"type":"integer","minimum":0});
            schema["required"] = json!(["task_id", "path"]);
        }
        if let Input::Operation(op) = self.input {
            op.extend(&mut schema)
        }
        schema
    }

    pub fn parse(&self, args: &Value) -> Result<(Uuid, Request), ToolError> {
        let obj = args.as_object().ok_or(ToolError::InvalidArguments)?;
        let id = args["task_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(ToolError::InvalidArguments)?;
        let request = match self.input {
            Input::Operation(op) if op.accepts(args) => Request::Operation(op, args.clone()),
            Input::Screen if obj.len() == 1 => Request::Screen,
            Input::File
                if obj
                    .keys()
                    .all(|k| matches!(k.as_str(), "task_id" | "path" | "root_index")) =>
            {
                let path = args["path"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(ToolError::InvalidArguments)?;
                let root_index = obj
                    .get("root_index")
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or(ToolError::InvalidArguments)
                    })
                    .transpose()?;
                Request::File {
                    path: path.into(),
                    root_index,
                }
            }
            _ => return Err(ToolError::InvalidArguments),
        };
        Ok((id, request))
    }
}

#[derive(Debug)]
pub enum Request {
    Operation(Operation, Value),
    File {
        path: String,
        root_index: Option<usize>,
    },
    Screen,
}

#[derive(Debug)]
pub enum WorkspaceEntry {
    Directory,
    File(u64),
}

/// Restricted operations anchored to the configured directory handle.
pub trait Workspace: Send + Sync + std::fmt::Debug {
    fn path(&self) -> &std::path::Path;
    fn child(&self, name: &str, create: bool) -> Result<Arc<dyn Workspace>, ToolError>;
    /// Each raw directory entry consumes one unit of the shared traversal budget.
    fn entries(
        &self,
        ctx: &TaskContext,
        remaining: &mut usize,
    ) -> Result<(Vec<(String, WorkspaceEntry)>, bool), ToolError>;
    fn list(&self, query: &str, ctx: &TaskContext)
    -> Result<(Vec<(String, u64)>, bool), ToolError>;
    fn open(&self, name: &str) -> Result<File, ToolError>;
    fn create(&self, name: &str) -> Result<File, ToolError>;
    fn edit(&self, name: &str) -> Result<File, ToolError>;
    fn move_file(&self, name: &str, destination: &str) -> Result<(), ToolError>;
}
#[derive(Debug)]
pub struct Program {
    pub executable: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub args: Vec<String>,
    pub timeout: Duration,
}
#[derive(Debug)]
pub enum ValidatedArgs {
    Terminal {
        op: Operation,
        args: Value,
        root: Arc<dyn Workspace>,
        shell: Option<Arc<Program>>,
        path: Vec<std::path::PathBuf>,
    },
    Workspace {
        op: Operation,
        args: Value,
        root: Arc<dyn Workspace>,
    },
    Program {
        op: Operation,
        name: String,
        profile: Arc<Program>,
    },
    Desktop {
        op: Operation,
        args: Value,
        programs: Arc<[std::path::PathBuf]>,
    },
    File {
        file: File,
        identity: FileId,
        overlaps_workspace: bool,
        limit: usize,
    },
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId(pub u64, pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Resource {
    Desktop,
    Process,
    Workspace,
    File(FileId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Exclusive,
    SharedRead,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Task,
    Call,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceClaim {
    pub key: Resource,
    pub mode: Mode,
    pub hold: Hold,
}

impl ResourceClaim {
    pub fn conflicts(self, other: Self) -> bool {
        self.key == other.key && (self.mode == Mode::Exclusive || other.mode == Mode::Exclusive)
    }
}

impl ValidatedArgs {
    /// The complete set is determined by authorized handles and operation type.
    /// The client never specifies a lock key or scope.
    pub fn claims(&self) -> Vec<ResourceClaim> {
        use Hold::{Call, Task};
        use Mode::{Exclusive, SharedRead};
        use Resource::{Desktop, Workspace};
        let primary = self.claim();
        let mut claims = vec![primary];
        match self {
            Self::File {
                overlaps_workspace: true,
                ..
            } => {
                claims.push(ResourceClaim {
                    key: Workspace,
                    mode: SharedRead,
                    hold: Call,
                });
            }
            Self::Terminal { .. } => {
                // A background command may outlive the call that started it.
                claims.push(ResourceClaim {
                    key: Workspace,
                    mode: Exclusive,
                    hold: primary.hold,
                });
                if cfg!(windows) {
                    claims.push(ResourceClaim {
                        key: Desktop,
                        mode: Exclusive,
                        hold: primary.hold,
                    });
                }
            }
            Self::Program { op, .. } => {
                if *op == Operation::Run {
                    claims.push(ResourceClaim {
                        key: Workspace,
                        mode: Exclusive,
                        hold: Call,
                    });
                    if cfg!(windows) {
                        claims.push(ResourceClaim {
                            key: Desktop,
                            mode: Exclusive,
                            hold: Call,
                        });
                    }
                } else {
                    claims.push(ResourceClaim {
                        key: Desktop,
                        mode: Exclusive,
                        hold: Task,
                    });
                }
            }
            _ => {}
        }
        claims
    }

    /// Primary resource for inspection. Dispatch must acquire the full set.
    pub fn claim(&self) -> ResourceClaim {
        match self {
            Self::Workspace { op, .. } => ResourceClaim {
                key: Resource::Workspace,
                mode: if op.mutates() {
                    Mode::Exclusive
                } else {
                    Mode::SharedRead
                },
                hold: Hold::Call,
            },
            Self::Terminal {
                op: Operation::SessionCreate,
                ..
            } => ResourceClaim {
                key: Resource::Process,
                mode: Mode::Exclusive,
                hold: Hold::Task,
            },
            Self::Terminal { .. } | Self::Program { .. } => ResourceClaim {
                key: Resource::Process,
                mode: Mode::Exclusive,
                hold: Hold::Call,
            },
            Self::Screen | Self::Desktop { .. } => ResourceClaim {
                key: Resource::Desktop,
                mode: Mode::Exclusive,
                hold: Hold::Task,
            },
            Self::File { identity, .. } => ResourceClaim {
                key: Resource::File(*identity),
                mode: Mode::SharedRead,
                hold: Hold::Call,
            },
        }
    }
}

#[derive(Clone)]
pub struct TaskContext {
    pub id: Uuid,
    instance: Uuid,
    stop: Arc<AtomicBool>,
    state: Arc<std::sync::Mutex<TaskState>>,
}
type TaskState = std::collections::HashMap<std::any::TypeId, Box<dyn std::any::Any + Send>>;
impl TaskContext {
    /// Fresh on requeue even if the client-facing task ID is preserved.
    pub fn instance(&self) -> Uuid {
        self.instance
    }
    /// Handlers share bounded state only within the owning scheduler task.
    pub fn with_state<T: Default + Send + 'static, R>(
        &self,
        f: impl FnOnce(&mut T) -> Result<R, ToolError>,
    ) -> Result<R, ToolError> {
        let mut states = self.state.lock().map_err(|_| ToolError::UnknownOutcome)?;
        if self.cancelled() {
            return Err(ToolError::Cancelled);
        }
        let state = states
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Box::<T>::default());
        f(state.downcast_mut::<T>().ok_or(ToolError::UnknownOutcome)?)
    }
    pub fn release(&self) {
        self.cancel();
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    pub fn new(id: Uuid) -> Self {
        Self {
            id,
            instance: Uuid::new_v4(),
            stop: Arc::default(),
            state: Arc::default(),
        }
    }
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolOutput {
    Picture {
        bytes: Vec<u8>,
        mime: &'static str,
        data: Value,
    },
    Text(String),
    Data(Value),
    Image {
        png: Vec<u8>,
        width: u32,
        height: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolError {
    InvalidArguments,
    UnknownTool,
    PathDenied,
    Protected,
    ReadLimitExceeded,
    InvalidUtf8,
    ProgramFailed,
    SessionUnavailable,
    TargetChanged,
    EditConflict,
    PlatformUnsupported,
    QueueFull,
    ResourceBusy,
    TaskNotReady,
    TaskBusy,
    Cancelled,
    Timeout,
    UnknownOutcome,
    AuditUnavailable,
}

impl ToolError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidArguments => "INVALID_ARGUMENTS",
            Self::UnknownTool => "UNKNOWN_TOOL",
            Self::PathDenied | Self::Protected => "PATH_DENIED",
            Self::ReadLimitExceeded => "READ_LIMIT_EXCEEDED",
            Self::InvalidUtf8 => "INVALID_UTF8",
            Self::ProgramFailed => "PROGRAM_FAILED",
            Self::SessionUnavailable => "SESSION_UNAVAILABLE",
            Self::TargetChanged => "TARGET_CHANGED",
            Self::EditConflict => "EDIT_CONFLICT",
            Self::PlatformUnsupported => "PLATFORM_UNSUPPORTED",
            Self::QueueFull => "QUEUE_FULL",
            Self::ResourceBusy => "RESOURCE_BUSY",
            Self::TaskNotReady => "TASK_NOT_READY",
            Self::TaskBusy => "TASK_BUSY",
            Self::Cancelled => "CANCELLED",
            Self::Timeout => "TOOL_TIMEOUT",
            Self::UnknownOutcome => "UNKNOWN_OUTCOME",
            Self::AuditUnavailable => "AUDIT_UNAVAILABLE",
        }
    }
    pub fn retryable(self) -> bool {
        matches!(
            self,
            Self::QueueFull | Self::ResourceBusy | Self::TaskBusy | Self::TaskNotReady
        )
    }
}

pub trait Tool: Send + Sync {
    fn spec(&self) -> &ToolSpec;
    fn available(&self) -> Result<(), ToolError> {
        Ok(())
    }
    /// Router calls this on a blocking worker and retains locks until it returns.
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("invalid tool registration")]
    Invalid,
    #[error("duplicate tool {0}")]
    Duplicate(String),
}

#[derive(Default)]
pub struct ToolRegistry(BTreeMap<String, Arc<dyn Tool>>);
impl ToolRegistry {
    pub fn register(&mut self, tool: impl Tool + 'static) -> Result<(), RegistryError> {
        let spec = tool.spec();
        let name = spec.name();
        if !valid_id(spec.id)
            || spec.timeout.is_zero()
            || match spec.input {
                Input::Operation(op) => spec.id != op.id() || spec.read_only == op.mutates(),
                _ => !spec.read_only,
            }
            || spec.description.is_empty()
            || spec.output_schema["type"] != "object"
        {
            return Err(RegistryError::Invalid);
        }
        if self.0.contains_key(&name) {
            return Err(RegistryError::Duplicate(name));
        }
        self.0.insert(name, Arc::new(tool));
        Ok(())
    }
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.0.get(name).cloned()
    }
    pub fn tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.0.values()
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() + 3 <= 64
        && id.split('.').count() == 4
        && id.split('.').all(|s| {
            s.split('_').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Dummy(ToolSpec);
    impl Tool for Dummy {
        fn spec(&self) -> &ToolSpec {
            &self.0
        }
        fn execute(&self, _: &TaskContext, _: ValidatedArgs) -> Result<ToolOutput, ToolError> {
            unreachable!()
        }
    }
    fn spec() -> ToolSpec {
        ToolSpec {
            id: "common.filesystem.file.read",
            description: "Read",
            input: Input::File,
            output_schema: json!({"type":"object"}),
            read_only: true,
            timeout: Duration::from_secs(1),
        }
    }
    #[test]
    fn unique_bounded_names() {
        for id in [
            "a.b.c",
            "a.b.c.d.e",
            "a._b.c.d",
            "a.b_.c.d",
            "a.b__b.c.d",
            "A.b.c.d",
            "a..c.d",
            &format!("a.b.c.{}", "d".repeat(56)),
        ] {
            assert!(!valid_id(id))
        }
        assert!(valid_id("a.b_1.c.d"));
        let mut reg = ToolRegistry::default();
        reg.register(Dummy(spec())).unwrap();
        assert!(matches!(
            reg.register(Dummy(spec())),
            Err(RegistryError::Duplicate(_))
        ));
        assert!(reg.get("common__filesystem__file__read").is_some());
    }
    #[test]
    fn schemas_match_strict_parser() {
        let id = Uuid::new_v4().to_string();
        let mut s = spec();
        let mut args = json!({"task_id":id,"path":"bom.txt","root_index":0});
        assert_eq!(s.input_schema()["additionalProperties"], false);
        assert!(s.parse(&args).is_ok());
        args["user_id"] = json!("admin");
        assert!(s.parse(&args).is_err());
        s.input = Input::Screen;
        assert!(s.parse(&args).is_err());
        assert!(s.parse(&json!({"task_id":id})).is_ok());
        assert_eq!(ValidatedArgs::Screen.claim().hold, Hold::Task);
    }
}
