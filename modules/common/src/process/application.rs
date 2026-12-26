//! Track only children started from approved application profiles. No PID lookup.
use super::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, mpsc::Receiver},
};

enum Status {
    Running(Receiver<std::io::Result<std::process::ExitStatus>>),
    Exited(Option<i32>),
    Unknown,
}
type Children = Arc<Mutex<BTreeMap<String, Status>>>;
struct Application(ToolSpec, Children);
pub(super) fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    let children = Children::default();
    for op in [Operation::Launch, Operation::Status] {
        let spec = ToolSpec {
            id: op.id(),
            description: op.description(),
            read_only: !op.mutates(),
            timeout: Duration::from_secs(10),
            input: Input::Operation(op),
            output_schema: json!({"type":"object","required":["state"]}),
        };
        registry.register(Application(spec, children.clone()))?;
    }
    Ok(())
}
impl Tool for Application {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::Program { op, profile, name } = args else {
            return Err(ToolError::InvalidArguments);
        };
        if Input::Operation(op) != self.0.input {
            return Err(ToolError::InvalidArguments);
        }
        let mut apps = self.1.lock().map_err(|_| ToolError::UnknownOutcome)?;
        if let Some(status) = apps.get_mut(&name)
            && let Status::Running(rx) = status
        {
            match rx.try_recv() {
                Ok(Ok(code)) => *status = Status::Exited(code.code()),
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => *status = Status::Unknown,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut started = false;
        if op == Operation::Launch
            && !matches!(apps.get(&name), Some(Status::Running(_) | Status::Unknown))
        {
            if ctx.cancelled() {
                return Err(Cancelled);
            }
            let mut child = command(&profile)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| ProgramFailed)?;
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(child.wait());
            });
            apps.insert(name.clone(), Status::Running(rx));
            started = true;
        }
        let data = match apps.get(&name) {
            None => json!({"state":"not_started"}),
            Some(Status::Running(_)) => json!({"state":"running","started":started}),
            Some(Status::Exited(code)) => json!({"state":"exited","exit_code":code}),
            Some(Status::Unknown) => return Err(ToolError::UnknownOutcome),
        };
        Ok(ToolOutput::Data(data))
    }
}
