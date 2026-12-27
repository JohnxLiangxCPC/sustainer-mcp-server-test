use mcp_config::{Backend, Config};
use mcp_logging::{Event, Journal, Record, Stream, Unavailable};
use mcp_registry::*;
use mcp_router::*;
use serde_json::json;
use std::{
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

#[derive(Default)]
struct Audit {
    events: Mutex<Vec<(Stream, Record)>>,
    fail: Mutex<Option<Event>>,
}
impl Journal for Audit {
    fn record(&self, s: Stream, r: Record) -> mcp_logging::Result<()> {
        if *self.fail.lock().unwrap() == Some(r.event) {
            return Err(Unavailable);
        }
        self.events.lock().unwrap().push((s, r));
        Ok(())
    }
}
struct Native {
    spec: ToolSpec,
    calls: Arc<AtomicUsize>,
    gate: Option<Arc<Barrier>>,
}
impl Tool for Native {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn execute(&self, _: &TaskContext, _: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(g) = &self.gate {
            g.wait();
            g.wait();
        }
        Ok(ToolOutput::Text("test".into()))
    }
}

const CAPTURE: &str = "common__desktop__screen__capture";
fn router(
    enabled: bool,
    gate: Option<Arc<Barrier>>,
) -> (Arc<Router>, Arc<Audit>, Arc<AtomicUsize>) {
    router_with_timeout(enabled, gate, Duration::from_secs(60))
}
fn router_with_timeout(
    enabled: bool,
    gate: Option<Arc<Barrier>>,
    timeout: Duration,
) -> (Arc<Router>, Arc<Audit>, Arc<AtomicUsize>) {
    #[cfg(windows)]
    let mut cfg = Config::parse(include_str!("../../../examples/windows.toml")).unwrap();
    #[cfg(not(windows))]
    let mut cfg = Config::parse(include_str!("../../../config.toml")).unwrap();
    cfg.modules.common.enabled = enabled;
    cfg.modules.common.functions = vec!["desktop.screen.capture".into()];
    cfg.platform.desktop.backend = Backend::Auto;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::default();
    registry
        .register(Native {
            spec: ToolSpec {
                id: "common.desktop.screen.capture",
                description: "native",
                input: Input::Screen,
                output_schema: json!({"type":"object"}),
                timeout,
                read_only: true,
            },
            calls: calls.clone(),
            gate,
        })
        .unwrap();
    let log = Arc::new(Audit::default());
    (
        Arc::new(Router::new(&cfg, &registry, log.clone()).unwrap()),
        log,
        calls,
    )
}
fn create(router: &Router, owner: Uuid) -> serde_json::Value {
    let Output::Task(t) = router
        .call(owner, "task_create", &json!({}))
        .result
        .unwrap()
    else {
        panic!()
    };
    json!({"task_id":t.task_id})
}
#[test]
fn disabled_forged_owner_and_extra_arguments_do_not_invoke_handlers() {
    let owner = Uuid::new_v4();
    for enabled in [true, false] {
        let (r, _, calls) = router(enabled, None);
        assert_eq!(r.tools().len(), enabled as usize);
        let mut args = create(&r, owner);
        let err = r.call(Uuid::new_v4(), CAPTURE, &args).result.unwrap_err();
        if !enabled {
            assert_eq!(err, ToolError::UnknownTool);
        }
        args["user_id"] = json!("admin");
        assert!(r.call(owner, CAPTURE, &args).result.is_err());
        assert_eq!(
            r.call(owner, "delete_logs", &args).result.unwrap_err(),
            ToolError::UnknownTool
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
#[test]
fn failed_completion_observation_is_retried_then_retired() {
    let (r, log, _) = router(false, None);
    let owner = Uuid::new_v4();
    let args = create(&r, owner);
    *log.fail.lock().unwrap() = Some(Event::TaskState);
    let reply = r.call(owner, "task_finish", &args);
    assert!(reply.result.is_ok() && reply.audit_failed);
    assert_eq!(r.tick(), Err(ToolError::AuditUnavailable));
    *log.fail.lock().unwrap() = None;
    r.tick().unwrap();
    r.tick().unwrap();
    assert!(r.call(owner, "task_finish", &args).result.is_ok());
    let events = log.events.lock().unwrap();
    let completed: Vec<_> = events
        .iter()
        .filter(|(_, r)| {
            r.event == Event::TaskState && r.status == Some(mcp_logging::Status::Completed)
        })
        .collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].1.task_id.unwrap().to_string(), args["task_id"]);
}

#[test]
fn audit_failure_stops_dispatch_and_terminal_failure_preserves_result() {
    let (r, log, calls) = router(true, None);
    let owner = Uuid::new_v4();
    let args = create(&r, owner);
    for event in [Event::Authorization, Event::PreExecution] {
        *log.fail.lock().unwrap() = Some(event);
        assert_eq!(
            r.call(owner, CAPTURE, &args).result.unwrap_err(),
            ToolError::AuditUnavailable
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    *log.fail.lock().unwrap() = Some(Event::Terminal);
    let reply = r.call(owner, CAPTURE, &args);
    assert!(reply.result.is_ok() && reply.audit_failed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let events = log.events.lock().unwrap();
    for kind in [
        Event::Authorization,
        Event::ToolStart,
        Event::PreExecution,
        Event::ToolEnd,
    ] {
        assert!(
            events
                .iter()
                .any(|(_, e)| e.request_id == reply.request_id && e.event == kind)
        );
    }
}
#[test]
fn cancellation_and_status_remain_available_while_native_code_is_blocked() {
    let gate = Arc::new(Barrier::new(2));
    let (r, log, _) = router(true, Some(gate.clone()));
    let owner = Uuid::new_v4();
    let a = create(&r, owner);
    let worker = std::thread::spawn({
        let r = Arc::clone(&r);
        let a = a.clone();
        move || r.call(owner, CAPTURE, &a)
    });
    gate.wait();
    let b = create(&r, owner);
    assert_eq!(
        r.call(owner, CAPTURE, &a).result.unwrap_err(),
        ToolError::TaskBusy
    );
    let Output::Task(cancel) = r.call(owner, "task_cancel", &a).result.unwrap() else {
        panic!()
    };
    assert_eq!(cancel.state, State::Draining);
    let Output::Task(waiting) = r.call(owner, "task_status", &b).result.unwrap() else {
        panic!()
    };
    assert_eq!(waiting.state, State::Queued);
    assert!(
        log.events
            .lock()
            .unwrap()
            .iter()
            .any(|(_, e)| e.metrics.is_some_and(|m| m.resources == 1))
    );
    gate.wait();
    assert_eq!(
        worker.join().unwrap().result.unwrap_err(),
        ToolError::Cancelled
    );
    let Output::Task(next) = r.call(owner, "task_status", &b).result.unwrap() else {
        panic!()
    };
    assert_eq!(next.state, State::Ready);
}

#[test]
fn interruption_is_bound_to_a_specific_call_and_worker_cleanup() {
    let gate = Arc::new(Barrier::new(2));
    let (r, _, _) = router(true, Some(gate.clone()));
    let owner = Uuid::new_v4();
    let a = create(&r, owner);
    let control = Arc::new(CallControl::default());
    let worker = std::thread::spawn({
        let r = r.clone();
        let control = control.clone();
        move || r.call_controlled(owner, CAPTURE, &a, &control)
    });
    gate.wait();
    assert!(
        r.interruption(owner, &CallControl::default(), true)
            .is_none()
    );
    assert!(r.interruption(owner, &control, false).is_none());
    let early = r.interruption(owner, &control, true).unwrap();
    assert_eq!(early.result.unwrap_err(), ToolError::Cancelled);
    assert!(r.running());
    gate.wait();
    let late = worker.join().unwrap();
    assert_eq!(late.request_id, early.request_id);
    assert!(!r.running());
    r.disconnect(owner).unwrap();
    assert_eq!(
        r.call(owner, "task_create", &json!({})).result.unwrap_err(),
        ToolError::Cancelled
    );
}

#[test]
fn timeout_reply_precedes_native_return_and_locks_survive() {
    let gate = Arc::new(Barrier::new(2));
    let (router, _, _) = router_with_timeout(true, Some(gate.clone()), Duration::from_millis(5));
    let owner = Uuid::new_v4();
    let a = create(&router, owner);
    let control = Arc::new(CallControl::default());
    let worker = std::thread::spawn({
        let router = router.clone();
        let control = control.clone();
        move || router.call_controlled(owner, CAPTURE, &a, &control)
    });
    gate.wait();
    std::thread::sleep(Duration::from_millis(10));
    let early = router.interruption(owner, &control, false).unwrap();
    assert_eq!(early.result.unwrap_err(), ToolError::Timeout);
    let b = create(&router, owner);
    assert_eq!(
        router.call(owner, CAPTURE, &b).result.unwrap_err(),
        ToolError::TaskNotReady
    );
    gate.wait();
    let late = worker.join().unwrap();
    assert_eq!(late.request_id, early.request_id);
    assert_eq!(late.result.unwrap_err(), ToolError::Timeout);
    assert!(!router.running());
}
