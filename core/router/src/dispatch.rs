use crate::{Scheduler, Snapshot, State};
use mcp_config::Config;
use mcp_logging::{Event, Journal, Record, Status, Stream};
use mcp_permission::Policy;
use mcp_registry::{Tool, ToolError, ToolOutput, ToolRegistry, ValidatedArgs};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ToolError>;
pub const MANAGEMENT: [&str; 4] = ["task_create", "task_status", "task_finish", "task_cancel"];

#[derive(Debug)]
pub enum Output {
    Task(Snapshot),
    Application(ToolOutput),
}
#[derive(Debug)]
pub struct Reply {
    pub result: Result<Output>,
    pub request_id: Uuid,
    pub audit_failed: bool,
}

/// Internal request identity is independent of the client-controlled JSON-RPC id.
pub struct CallControl {
    request_id: Uuid,
    cancelled: AtomicBool,
}
impl Default for CallControl {
    fn default() -> Self {
        Self {
            request_id: Uuid::new_v4(),
            cancelled: AtomicBool::new(false),
        }
    }
}

struct Runtime {
    disconnected: HashSet<Uuid>,
    active: HashMap<(Uuid, Uuid), Uuid>, // (connection, request) -> task

    scheduler: Scheduler,
    reported: HashMap<Uuid, State>,
    quarantined: bool,
}

pub struct Router {
    policy: Policy,
    runtime: Mutex<Runtime>,
    journal: Arc<dyn Journal>,
}

enum Operation {
    Manage(&'static str, Option<Uuid>),
    Call(Arc<dyn Tool>, Uuid, Uuid, ValidatedArgs),
}

impl Router {
    pub fn new(cfg: &Config, registry: &ToolRegistry, journal: Arc<dyn Journal>) -> Result<Self> {
        let policy = Policy::build(cfg, registry)?;
        #[cfg(windows)]
        for profile in policy.installations() {
            mcp_logging::check_installation(&profile.executable, &profile.cwd)
                .map_err(|_| ToolError::PathDenied)?;
        }
        let router = Self {
            policy,
            runtime: Mutex::new(Runtime {
                scheduler: Scheduler::new(&cfg.scheduler),
                disconnected: HashSet::new(),
                active: HashMap::new(),
                reported: HashMap::new(),
                quarantined: false,
            }),
            journal,
        };
        let mut available = 0;
        for tool in router.policy.candidates() {
            let mut r = Record::new(Event::Platform);
            r.tool_id = Some(tool.spec().id);
            match tool.available() {
                Ok(()) => {
                    r.status = Some(Status::Ready);
                    available += 1;
                }
                Err(e) => {
                    r.error_code = Some(e.code());
                    r.status = Some(Status::Unavailable);
                }
            }
            router.log(Stream::System, r)?;
        }
        if available == 0 {
            let mut r = Record::new(Event::Platform);
            r.error_code = Some("NO_ACTIVE_TOOLS");
            router.log(Stream::System, r)?;
        }
        Ok(router)
    }

    fn log(&self, stream: Stream, record: Record) -> Result<()> {
        self.journal
            .record(stream, record)
            .map_err(|_| ToolError::AuditUnavailable)
    }

    pub fn input_schema(&self, spec: &mcp_registry::ToolSpec) -> Value {
        let mut schema = spec.input_schema();
        if let Some((key, choices)) = self.policy.choices(spec.input) {
            schema["properties"][key]["enum"] = serde_json::json!(choices);
        }
        schema
    }

    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.policy
            .candidates()
            .filter(|t| t.available().is_ok())
            .cloned()
            .collect()
    }

    fn prepare(&self, owner: Uuid, name: &str, args: &Value, r: &mut Record) -> Result<Operation> {
        if let Some(&key) = MANAGEMENT.iter().find(|&&k| k == name) {
            r.tool_id = Some(key);
            let obj = args.as_object().ok_or(ToolError::InvalidArguments)?;
            if key == "task_create" && obj.is_empty() {
                return Ok(Operation::Manage(key, None));
            }
            if obj.len() != 1 || key == "task_create" {
                return Err(ToolError::InvalidArguments);
            }
            let id = args["task_id"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(ToolError::InvalidArguments)?;
            let mut rt = self.runtime.lock().unwrap();
            rt.scheduler.tick(Instant::now());
            rt.scheduler.check_owner(owner, id)?;
            r.task_id = Some(id);
            return Ok(Operation::Manage(key, Some(id)));
        }
        let tool = self.policy.lookup(name)?;
        r.tool_id = Some(tool.spec().id);
        tool.available().map_err(|_| ToolError::UnknownTool)?;
        let (id, req) = tool.spec().parse(args)?;
        let instance = {
            let mut rt = self.runtime.lock().unwrap();
            rt.scheduler.tick(Instant::now());
            rt.scheduler.instance(owner, id)?
        };
        r.task_id = Some(id);
        let validated = self.policy.authorize(req)?;
        #[cfg(windows)]
        if let ValidatedArgs::Program { profile, .. }
        | ValidatedArgs::Terminal {
            shell: Some(profile),
            ..
        } = &validated
        {
            mcp_logging::check_installation(&profile.executable, &profile.cwd)
                .map_err(|_| ToolError::PathDenied)?;
        }
        Ok(Operation::Call(tool, id, instance, validated))
    }

    /// Run from a blocking worker. A dropped MCP future cannot release a live native operation.
    pub fn call(&self, owner: Uuid, name: &str, args: &Value) -> Reply {
        self.call_controlled(owner, name, args, &CallControl::default())
    }

    pub fn call_controlled(
        &self,
        owner: Uuid,
        name: &str,
        args: &Value,
        control: &CallControl,
    ) -> Reply {
        let now = Instant::now();
        let mut r = Record::new(Event::Authorization);
        r.request_id = control.request_id;
        let op = self.prepare(owner, name, args, &mut r);
        if let Err(e) = &op {
            r.status = Some(Status::Denied);
            r.error_code = Some(e.code());
            if *e == ToolError::Protected {
                r.event = Event::LogPathProtected;
            }
        } else {
            r.status = Some(Status::Allowed);
        }
        let safe = matches!(
            op,
            Ok(Operation::Manage(
                "task_status" | "task_cancel" | "task_finish",
                _
            ))
        );
        let auth = self.log(Stream::Audit, r);
        let mut audit_failed = auth.is_err();
        let result = match op {
            Err(e) if auth.is_ok() => Err(e),
            Err(_) => Err(ToolError::AuditUnavailable),
            Ok(op) => {
                let start = Record {
                    event: Event::ToolStart,
                    status: Some(Status::Started),
                    ..r
                };
                let ack = auth
                    .and_then(|_| self.log(Stream::Tool, start))
                    .and_then(|_| {
                        self.log(
                            Stream::Audit,
                            Record {
                                event: Event::PreExecution,
                                ..start
                            },
                        )
                    });
                audit_failed |= ack.is_err();
                if ack.is_err() && !safe {
                    Err(ToolError::AuditUnavailable)
                } else {
                    self.execute(owner, op, &mut r, control)
                }
            }
        };
        let error = result.as_ref().err().copied();
        r.error_code = error.map(ToolError::code);
        r.duration_ms = Some(now.elapsed().as_millis() as u64);
        r.status = Some(if error.is_some() {
            Status::Failed
        } else {
            Status::Succeeded
        });
        r.event = Event::Terminal;
        audit_failed |= self.log(Stream::Audit, r).is_err();
        r.event = match error {
            Some(ToolError::Cancelled) => Event::ToolCancelled,
            Some(ToolError::Timeout) => Event::ToolTimeout,
            _ => Event::ToolEnd,
        };
        audit_failed |= self.log(Stream::Tool, r).is_err();
        if error.is_some() {
            audit_failed |= self
                .log(
                    Stream::Error,
                    Record {
                        event: Event::Failure,
                        ..r
                    },
                )
                .is_err();
        }
        audit_failed |= self.observe(r).is_err();
        Reply {
            result,
            request_id: r.request_id,
            audit_failed,
        }
    }

    /// Only the matching worker can own this interruption. A stale notification
    /// cannot cancel a later operation on the same task.
    pub fn interruption(&self, owner: Uuid, control: &CallControl, cancel: bool) -> Option<Reply> {
        let mut rt = self.runtime.lock().unwrap();
        if cancel {
            control.cancelled.store(true, Ordering::Release);
        }
        let request_id = control.request_id;
        let &id = rt.active.get(&(owner, request_id))?;
        let now = Instant::now();
        if cancel {
            rt.scheduler.cancel(owner, id, now).ok()?;
        }
        rt.scheduler.tick(now);
        let snapshot = rt.scheduler.status(owner, id).ok()?;
        if snapshot.state != State::Draining {
            return None;
        }
        let error = if snapshot.reason == Some(ToolError::Timeout.code()) {
            ToolError::Timeout
        } else {
            ToolError::Cancelled
        };
        Some(Reply {
            result: Err(error),
            request_id,
            audit_failed: false,
        })
    }

    fn execute(
        &self,
        owner: Uuid,
        op: Operation,
        r: &mut Record,
        control: &CallControl,
    ) -> Result<Output> {
        match op {
            Operation::Manage(name, id) => {
                let mut rt = self.runtime.lock().unwrap();
                if rt.disconnected.contains(&owner) || control.cancelled.load(Ordering::Acquire) {
                    return Err(ToolError::Cancelled);
                }
                let now = Instant::now();
                let s = &mut rt.scheduler;
                let snapshot = match (name, id) {
                    ("task_create", None) => s.create(owner, now)?,
                    ("task_status", Some(id)) => {
                        s.tick(now);
                        s.status(owner, id)?
                    }
                    ("task_finish", Some(id)) => s.finish(owner, id, now)?,
                    ("task_cancel", Some(id)) => s.cancel(owner, id, now)?,
                    _ => return Err(ToolError::InvalidArguments),
                };
                r.task_id = snapshot.task_id.parse().ok();
                Ok(Output::Task(snapshot))
            }
            Operation::Call(tool, id, instance, args) => {
                let claims = args.claims();
                let ctx = {
                    let mut rt = self.runtime.lock().unwrap();
                    if rt.disconnected.contains(&owner) || control.cancelled.load(Ordering::Acquire)
                    {
                        return Err(ToolError::Cancelled);
                    }
                    if rt.active.contains_key(&(owner, r.request_id)) {
                        return Err(ToolError::TaskBusy);
                    }
                    let ctx = rt.scheduler.acquire(
                        owner,
                        id,
                        instance,
                        &claims,
                        tool.spec().timeout,
                        Instant::now(),
                    )?;
                    rt.active.insert((owner, r.request_id), id);
                    ctx
                };
                let result = self.observe(*r).and_then(|_| {
                    if ctx.cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    catch_unwind(AssertUnwindSafe(|| tool.execute(&ctx, args)))
                        .unwrap_or(Err(ToolError::UnknownOutcome))
                });
                let fatal = result.as_ref().err().copied().filter(|e| {
                    matches!(e, ToolError::SessionUnavailable | ToolError::UnknownOutcome)
                });
                let mut rt = self.runtime.lock().unwrap();
                rt.active.remove(&(owner, r.request_id));
                rt.scheduler.returned(id, fatal, Instant::now())?;
                result.map(Output::Application)
            }
        }
    }

    fn observe(&self, r: Record) -> Result<()> {
        let mut rt = self.runtime.lock().unwrap();
        let mut states = HashMap::new();
        let mut changed = false;
        for (id, state) in rt.scheduler.observations() {
            if !state.terminal() {
                states.insert(id, state);
            }
            if rt.reported.get(&id) == Some(&state) {
                continue;
            }
            let status = Some(match state {
                State::Queued => Status::Queued,
                State::Ready => Status::Ready,
                State::Running => Status::Running,
                State::Draining => Status::Draining,
                State::Cancelled => Status::Cancelled,
                State::Expired => Status::Expired,
                State::Completed => Status::Completed,
                State::Failed => Status::Failed,
            });
            self.log(
                Stream::System,
                Record {
                    event: Event::TaskState,
                    task_id: Some(id),
                    status,
                    ..r
                },
            )?;
            changed = true;
        }
        if !rt.quarantined && rt.scheduler.manual_review() {
            eprintln!("MANUAL_REVIEW");
            self.log(Stream::System, Record::new(Event::ManualReview))?;
            rt.quarantined = true;
        }
        if changed {
            self.log(
                Stream::System,
                Record {
                    event: Event::Metrics,
                    metrics: Some(rt.scheduler.metrics()),
                    ..r
                },
            )?;
        }
        rt.scheduler.acknowledge();
        rt.reported = states;
        Ok(())
    }

    pub fn tick(&self) -> Result<()> {
        self.runtime.lock().unwrap().scheduler.tick(Instant::now());
        self.observe(Record::new(Event::TaskState))
    }

    pub fn disconnect(&self, owner: Uuid) -> Result<()> {
        {
            let mut rt = self.runtime.lock().unwrap();
            rt.disconnected.insert(owner);
            rt.scheduler.disconnect(owner, Instant::now());
        }
        self.observe(Record::new(Event::TaskState))
    }
    pub fn running(&self) -> bool {
        self.runtime
            .lock()
            .unwrap()
            .scheduler
            .metrics()
            .running_tasks
            > 0
    }
}
