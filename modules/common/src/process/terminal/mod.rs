//! Task-owned, opt-in command shells. The OS account is the security boundary.
mod report;
mod wire;
use super::*;
use Operation as Op;
use ToolError::{InvalidArguments, PathDenied, ResourceBusy};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;
use wire::Shell;

type Sessions = BTreeMap<Uuid, Session>;
#[derive(Default)]
struct Progress {
    streams: [Vec<u8>; 2],
    truncated: bool,
    result: Option<Result<i32, &'static str>>,
}
struct Job {
    id: Uuid,
    stop: AtomicBool,
    progress: Mutex<Progress>,
    finished: std::sync::Condvar,
}
impl Job {
    fn append(&self, index: usize, data: &[u8]) {
        let mut p = self.progress.lock().unwrap();
        let n = data.len().min(LIMIT - p.streams[index].len());
        p.streams[index].extend_from_slice(&data[..n]);
        p.truncated |= n < data.len();
    }
    fn wait(&self, ctx: &TaskContext, ms: u64) -> Result<(), ToolError> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut progress = self.progress.lock().unwrap();
        while progress.result.is_none() {
            if ctx.cancelled() {
                return Err(Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            // Task cancellation has no condvar. Recheck it even for a silent child.
            progress = self
                .finished
                .wait_timeout(progress, left.min(Duration::from_millis(50)))
                .unwrap()
                .0;
        }
        Ok(())
    }
    fn snapshot(&self, output: bool) -> Value {
        let p = self.progress.lock().unwrap();
        let state = match p.result {
            None => "running",
            Some(Ok(_)) => "completed",
            Some(Err(reason)) => reason,
        };
        let mut value = json!({"operation_id":self.id,"state":state,"exit_code":p.result.and_then(Result::ok),"truncated":p.truncated});
        if output {
            value["stdout"] = json!(String::from_utf8_lossy(&p.streams[0]));
            value["stderr"] = json!(String::from_utf8_lossy(&p.streams[1]));
        }
        value
    }
}
struct Session {
    name: String,
    shell: Option<Shell>,
    worker: Option<thread::JoinHandle<Option<Shell>>>,
    latest: Option<Arc<Job>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(job) = &self.latest {
            job.stop.store(true, Ordering::Release)
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Session {
    fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
            && self
                .latest
                .as_ref()
                .is_some_and(|job| job.progress.lock().unwrap().result.is_none())
    }
    fn reap(&mut self) -> Result<(), ToolError> {
        if self.busy() {
            return Err(ResourceBusy);
        }
        if let Some(worker) = self.worker.take() {
            self.shell = worker.join().map_err(|_| ToolError::UnknownOutcome)?;
        }
        Ok(())
    }
    fn run(
        &mut self,
        ctx: &TaskContext,
        script: String,
        wait: bool,
        timeout: u64,
    ) -> Result<Value, ToolError> {
        self.reap()?;
        if self.name == "cmd" && (script.contains(['\r', '\n']) || script.len() > 7600) {
            return Err(InvalidArguments);
        }
        let shell = self.shell.take().ok_or(ProgramFailed)?;
        let job = Arc::new(Job {
            id: Uuid::new_v4(),
            stop: AtomicBool::new(false),
            progress: Default::default(),
            finished: Default::default(),
        });
        let work = job.clone();
        let name = self.name.clone();
        self.latest = Some(job.clone());
        let deadline = Instant::now() + Duration::from_secs(timeout);
        self.worker = Some(
            thread::Builder::new()
                .spawn(move || {
                    let result = shell.run(&name, &script, &work, deadline);
                    let shell = result.is_ok().then_some(shell);
                    work.progress.lock().unwrap().result = Some(result);
                    work.finished.notify_all();
                    shell
                })
                .map_err(|_| ProgramFailed)?,
        );
        if wait {
            while self.busy() {
                if ctx.cancelled() {
                    job.stop.store(true, Ordering::Release)
                }
                thread::sleep(Duration::from_millis(10));
            }
            self.reap()?;
            if ctx.cancelled() {
                return Err(Cancelled);
            }
        }
        Ok(job.snapshot(wait))
    }
}
fn key(args: &Value, name: &str) -> Result<Uuid, ToolError> {
    args[name]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(InvalidArguments)
}
fn directory_script(name: &str, target: Option<&str>) -> Result<String, ToolError> {
    let cmd = match (name, target) {
        ("cmd", None) => "cd".into(),
        ("cmd", Some(p)) if !p.contains(['%', '!', '"', '\n', '\r']) => {
            format!("cd /d \"{p}\" && cd")
        }
        ("cmd", _) => return Err(InvalidArguments),
        ("pwsh" | "powershell", None) => "(Get-Location).Path".into(),
        ("pwsh" | "powershell", Some(p)) => format!(
            "Set-Location -ErrorAction Stop -LiteralPath '{}'; (Get-Location).Path",
            p.replace('\'', "''")
        ),
        (_, None) => "pwd -P".into(),
        (_, Some(p)) => format!("cd '{}' && pwd -P", p.replace('\'', "'\\''")),
    };
    Ok(cmd)
}
struct Terminal(ToolSpec);
pub(super) fn register(r: &mut ToolRegistry) -> Result<(), RegistryError> {
    for &op in Op::ALL.iter().filter(|o| o.terminal()) {
        r.register(Terminal(ToolSpec {
            id: op.id(),
            description: op.description(),
            read_only: !op.mutates(),
            timeout: Duration::from_secs(match op {
                Op::Execute => 1810,
                Op::GetDir | Op::SetDir => 75,
                _ => 30,
            }),
            input: Input::Operation(op),
            output_schema: json!({"type":"object"}),
        }))?;
    }
    Ok(())
}
impl Tool for Terminal {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn execute(
        &self,
        ctx: &TaskContext,
        validated: ValidatedArgs,
    ) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::Terminal { op, args, .. } = &validated else {
            return Err(InvalidArguments);
        };
        if self.0.input != Input::Operation(*op) {
            return Err(InvalidArguments);
        }
        let format = args.get("test_format").cloned();
        let mut result = ctx.with_state(|sessions| execute(ctx, validated, sessions))?;
        if let Some(Value::String(format)) = format {
            result["test_report"] = report::summarize(&format, &result);
        }
        Ok(ToolOutput::Data(result))
    }
}

fn execute(
    ctx: &TaskContext,
    validated: ValidatedArgs,
    sessions: &mut Sessions,
) -> Result<Value, ToolError> {
    let ValidatedArgs::Terminal {
        op,
        args,
        mut root,
        shell,
        path,
    } = validated
    else {
        return Err(InvalidArguments);
    };

    if op == Op::SessionCreate {
        if sessions.len() >= 4 {
            return Err(ResourceBusy);
        }
        let name = args["shell"].as_str().ok_or(InvalidArguments)?;
        let shell = Shell::start(
            name,
            shell.as_deref().ok_or(PathDenied)?,
            root.path(),
            &path,
        )?;
        let id = Uuid::new_v4();
        sessions.insert(
            id,
            Session {
                name: name.into(),
                shell: Some(shell),
                worker: None,
                latest: None,
            },
        );
        return Ok(json!({"session_id":id,"shell":name,"state":"ready"}));
    }
    if op == Op::SessionList {
        let mut list = vec![];
        for (id, s) in sessions {
            let state = if s.busy() {
                "running"
            } else {
                s.reap()?;
                if s.shell.is_some() { "ready" } else { "closed" }
            };
            list.push(json!({"session_id":id,"shell":s.name,"state":state,"operation_id":s.latest.as_ref().map(|j|j.id)}));
        }
        return Ok(json!({"sessions":list}));
    }
    let id = key(&args, "session_id")?;
    if op == Op::SessionClose {
        drop(sessions.remove(&id).ok_or(PathDenied)?);
        return Ok(json!({"state":"closed"}));
    }
    let s = sessions.get_mut(&id).ok_or(PathDenied)?;
    match op {
        Op::Execute | Op::Async => {
            let script = args["command"].as_str().ok_or(InvalidArguments)?;
            s.run(
                ctx,
                script.into(),
                op == Op::Execute,
                args["timeout_secs"].as_u64().unwrap_or(120),
            )
        }
        Op::GetDir | Op::SetDir => {
            let target = if op == Op::SetDir {
                let rel = args["path"].as_str().ok_or(InvalidArguments)?;
                if rel != "." {
                    for part in rel.split('/') {
                        root = root.child(part, false)?;
                    }
                }
                Some(root.path().to_str().ok_or(PathDenied)?)
            } else {
                None
            };
            let script = directory_script(&s.name, target)?;
            // A cold Windows PowerShell module load can take over 30 seconds.
            let seconds = if matches!(s.name.as_str(), "powershell" | "pwsh") {
                60
            } else {
                10
            };
            let value = s.run(ctx, script, true, seconds)?;
            if value["exit_code"] != 0 {
                return Err(ProgramFailed);
            }
            Ok(
                json!({"path":value["stdout"].as_str().unwrap_or_default().trim_end_matches(['\r','\n'])}),
            )
        }
        Op::Output | Op::JobStatus | Op::Cancel => {
            let op_id = key(&args, "operation_id")?;
            let job = s
                .latest
                .as_ref()
                .filter(|j| j.id == op_id)
                .ok_or(PathDenied)?
                .clone();
            if let Some(ms) = args["wait_ms"].as_u64() {
                job.wait(ctx, ms)?;
            }
            if op == Op::Cancel {
                job.stop.store(true, Ordering::Release);
                if let Some(worker) = s.worker.take() {
                    s.shell = worker.join().map_err(|_| ToolError::UnknownOutcome)?
                }
            }
            Ok(job.snapshot(op == Op::Output))
        }
        _ => Err(InvalidArguments),
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_shells_preserve_variables_and_exit_codes() {
    let ctx = TaskContext::new(Uuid::new_v4());
    let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    for (name, exe, init, read) in [
        (
            "cmd",
            "cmd.exe",
            "set TEST_LABEL=ready",
            "echo %TEST_LABEL%",
        ),
        (
            "powershell",
            r"WindowsPowerShell\v1.0\powershell.exe",
            "$env:TEST_LABEL='ready'",
            "Write-Output $env:TEST_LABEL",
        ),
    ] {
        let p = Program {
            executable: root.join(exe),
            cwd: root.clone(),
            args: vec![],
            timeout: Duration::ZERO,
        };
        let shell = Shell::start(name, &p, &root, &[]).unwrap();
        let mut s = Session {
            name: name.into(),
            shell: Some(shell),
            worker: None,
            latest: None,
        };
        let change = directory_script(name, Some(root.to_str().unwrap())).unwrap();
        for command in [
            init,
            read,
            &change,
            "cmd.exe /d /c echo native-output",
            "cmd.exe /d /c exit 7",
        ] {
            let v = s.run(&ctx, command.into(), true, 75).unwrap();
            let expected = if command.ends_with("exit 7") { 7 } else { 0 };
            assert_eq!(v["exit_code"], expected, "{name} {command} {v}");
            if command == change {
                assert!(
                    v["stdout"]
                        .as_str()
                        .unwrap()
                        .to_lowercase()
                        .contains("system32"),
                    "{name} {v}"
                );
            }
            if command.ends_with("native-output") {
                assert!(
                    v["stdout"].as_str().unwrap().contains("native-output"),
                    "{name} {v}"
                );
            }
            if command == read {
                assert!(
                    v["stdout"].as_str().unwrap().contains("ready"),
                    "{name} {v}"
                );
            }
        }
    }
}
