//! Fixed arguments come entirely from protected configuration. No shell expansion here.
use ToolError::{Cancelled, ProgramFailed, Timeout};
use mcp_registry::{
    Input, Operation, Program, RegistryError, TaskContext, Tool, ToolError, ToolOutput,
    ToolRegistry, ToolSpec, ValidatedArgs,
};
use serde_json::json;
use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

mod application;
mod terminal;
#[cfg(windows)]
mod windows;
const LIMIT: usize = 64 * 1024;

struct Runner(ToolSpec);
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    application::register(registry)?;
    terminal::register(registry)?;
    let op = Operation::Run;
    registry.register(Runner(ToolSpec{id:op.id(),description:op.description(),read_only:false,timeout:Duration::from_secs(125),input:Input::Operation(op),output_schema:json!({"type":"object","required":["stdout","stderr","exit_code","truncated"]})}))
}
impl Tool for Runner {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::Program {
            op: Operation::Run,
            profile,
            ..
        } = args
        else {
            return Err(ToolError::InvalidArguments);
        };
        run(ctx, &profile)
    }
}
fn command(profile: &Program) -> Command {
    // cmd.exe also scans its own command line. The slash in System32/cmd.exe
    // can be parsed as its /c switch. Rebuild with native separators before spawn.
    #[cfg(windows)]
    let executable: std::path::PathBuf = profile.executable.components().collect();
    #[cfg(target_os = "linux")]
    let executable = &profile.executable;
    let mut cmd = Command::new(executable);
    cmd.args(&profile.args)
        .current_dir(&profile.cwd)
        .stdin(Stdio::null())
        .env_clear();
    #[cfg(target_os = "linux")]
    cmd.env("PATH", "/usr/bin:/bin").env("LANG", "C.UTF-8");
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}
struct Group {
    child: Child,
    #[cfg(target_os = "linux")]
    finished: bool,
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
}
impl Group {
    #[cfg(target_os = "linux")]
    fn exited(&self) -> Result<bool, ToolError> {
        // Leave the leader unreaped until group cleanup so the PID cannot be reused.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                self.child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) != 0
            {
                return Err(ToolError::UnknownOutcome);
            }
            Ok(info.si_pid() != 0)
        }
    }
    #[cfg(windows)]
    fn exited(&mut self) -> Result<bool, ToolError> {
        self.child
            .try_wait()
            .map(|s| s.is_some())
            .map_err(|_| ToolError::UnknownOutcome)
    }
    fn spawn(cmd: &mut Command) -> Result<Self, ToolError> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let child = cmd.process_group(0).spawn().map_err(|_| ProgramFailed)?;
            Ok(Self {
                child,
                finished: false,
            })
        }
        #[cfg(windows)]
        {
            windows::spawn(cmd)
        }
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        // SAFETY: this is the private process group created for this invocation.
        unsafe {
            if !self.finished {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Windows closes the non-inheritable kill-on-close job on return.
    }
}
fn collect(
    mut pipe: impl Read + Send + 'static,
) -> mpsc::Receiver<std::io::Result<(String, bool)>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0; 8192];
        let mut truncated = false;
        let result = (|| {
            loop {
                let n = pipe.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                let take = n.min(LIMIT - buf.len());
                buf.extend_from_slice(&chunk[..take]);
                truncated |= take < n;
            }
            Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
        })();
        let _ = tx.send(result);
    });
    rx
}

fn run(ctx: &TaskContext, p: &Program) -> Result<ToolOutput, ToolError> {
    if ctx.cancelled() {
        return Err(Cancelled);
    }
    let start = Instant::now();
    let mut group = Group::spawn(command(p).stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let out = collect(group.child.stdout.take().ok_or(ProgramFailed)?);
    let err = collect(group.child.stderr.take().ok_or(ProgramFailed)?);
    let status = loop {
        if ctx.cancelled() {
            return Err(Cancelled);
        }
        if start.elapsed() >= p.timeout {
            return Err(Timeout);
        }
        if group.exited()? {
            #[cfg(target_os = "linux")]
            {
                // The leader is still a zombie, so this can only target our group.
                unsafe {
                    libc::kill(-(group.child.id() as i32), libc::SIGKILL);
                }
                group.finished = true;
            }
            break group.child.wait().map_err(|_| ToolError::UnknownOutcome)?;
        }
        thread::sleep(Duration::from_millis(10));
    };
    drop(group);
    let receive = |rx: mpsc::Receiver<std::io::Result<(String, bool)>>| {
        rx.recv_timeout(Duration::from_secs(1))
            .map_err(|_| ToolError::UnknownOutcome)?
            .map_err(|_| ToolError::UnknownOutcome)
    };
    let (stdout, a) = receive(out)?;
    let (stderr, b) = receive(err)?;
    Ok(ToolOutput::Data(
        json!({"exit_code":status.code(),"stdout":stdout,"stderr":stderr,"truncated":a||b}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    #[test]
    fn drains_output_but_limits_response() {
        let read = collect(std::io::Cursor::new(vec![b'a'; LIMIT + 100]));
        let (s, truncated) = read.recv().unwrap().unwrap();
        assert!(truncated);
        assert_eq!(s.len(), LIMIT);
    }
    #[test]
    fn process_deadlines_exit_status_and_cancellation() {
        let ctx = TaskContext::new(Uuid::new_v4());
        #[cfg(target_os = "linux")]
        let (exe, ok, wait) = (
            "/usr/bin/dash".into(),
            vec!["-c", "printf result; printf problem >&2; exit 7"],
            vec!["-c", "sleep 20 & wait"],
        );
        #[cfg(windows)]
        let (exe, ok, wait) = (
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/cmd.exe"),
            vec![
                "/d",
                "/a",
                "/c",
                "echo result & echo problem 1>&2 & exit /b 7",
            ],
            vec![
                "/d",
                "/c",
                "%SystemRoot%\\System32\\ping.exe -n 15 127.0.0.1 >nul",
            ],
        );
        let mut p = Program {
            executable: exe,
            cwd: std::env::current_dir().unwrap(),
            args: ok.into_iter().map(String::from).collect(),
            timeout: Duration::from_secs(5),
        };
        let ToolOutput::Data(data) = run(&ctx, &p).unwrap() else {
            panic!()
        };
        assert_eq!(data["exit_code"], 7);
        assert!(
            data["stdout"].as_str().unwrap().contains("result"),
            "{data}"
        );
        assert!(
            data["stderr"].as_str().unwrap().contains("problem"),
            "{data}"
        );
        p.args = wait.into_iter().map(String::from).collect();
        p.timeout = Duration::from_millis(200);
        assert_eq!(run(&ctx, &p), Err(Timeout));
        let other = ctx.clone();
        p.timeout = Duration::from_secs(5);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            other.cancel();
        });
        assert_eq!(run(&ctx, &p), Err(Cancelled));
    }
}
