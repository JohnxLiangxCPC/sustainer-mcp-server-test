use crate::{Level, Result, Unavailable};
use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Event {
    Startup,
    Shutdown,
    Configuration,
    Platform,
    TaskState,
    RotationDue,
    RotationComplete,
    Recovery,
    Authorization,
    PreExecution,
    Terminal,
    LogPathProtected,
    ProtocolRejected,
    ToolStart,
    ToolEnd,
    ToolCancelled,
    ToolTimeout,
    Failure,
    Metrics,
    ManualReview,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Allowed,
    Denied,
    Started,
    Succeeded,
    Failed,
    Queued,
    Ready,
    Running,
    Draining,
    Completed,
    Cancelled,
    Expired,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Metrics {
    pub queue_depth: usize,
    pub running_tasks: usize,
    pub timeouts: u64,
    pub resources: usize,
}

/// No arbitrary messages, argument bags, paths or exception text enter the formatter.
#[derive(Clone, Copy, Debug)]
pub struct Record {
    pub event: Event,
    pub task_id: Option<Uuid>,
    pub request_id: Uuid,
    pub tool_id: Option<&'static str>,
    pub status: Option<Status>,
    pub duration_ms: Option<u64>,
    pub error_code: Option<&'static str>,
    pub metrics: Option<Metrics>,
}
impl Record {
    pub fn new(event: Event) -> Self {
        Self {
            event,
            task_id: None,
            request_id: Uuid::new_v4(),
            tool_id: None,
            status: None,
            duration_ms: None,
            error_code: None,
            metrics: None,
        }
    }
    pub fn level(&self) -> Level {
        if self.event == Event::Failure {
            Level::Error
        } else if self.error_code.is_some()
            || matches!(self.event, Event::ManualReview | Event::RotationDue)
        {
            Level::Warn
        } else {
            Level::Info
        }
    }
}

pub fn valid_device(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

pub fn line(device: &str, level: Level, r: &Record, now: OffsetDateTime) -> Result<Vec<u8>> {
    if !valid_device(device)
        || !matches!(
            r.tool_id,
            None | Some(
                "task_create"
                    | "task_status"
                    | "task_finish"
                    | "task_cancel"
                    | "common.transfer.upload.begin"
                    | "common.transfer.upload.chunk"
                    | "common.transfer.upload.finish"
                    | "common.transfer.upload.abort"
                    | "common.transfer.download.chunk"
                    | "common.transfer.file.info"
                    | "common.terminal.session.create"
                    | "common.terminal.session.list"
                    | "common.terminal.session.close"
                    | "common.terminal.command.execute"
                    | "common.terminal.command.execute_async"
                    | "common.terminal.command.output"
                    | "common.terminal.command.status"
                    | "common.terminal.command.cancel"
                    | "common.terminal.directory.get"
                    | "common.terminal.directory.set"
                    | "common.desktop.ui.snapshot"
                    | "common.desktop.ui.search"
                    | "common.desktop.ui.expand"
                    | "common.desktop.ui.inspect"
                    | "common.desktop.ui.read_text"
                    | "common.desktop.ui.action"
                    | "common.desktop.actions.execute"
                    | "common.filesystem.file.read"
                    | "common.filesystem.project.create_file"
                    | "common.filesystem.project.apply_changes"
                    | "common.filesystem.file.create"
                    | "common.filesystem.file.edit"
                    | "common.filesystem.file.copy"
                    | "common.filesystem.file.move"
                    | "common.filesystem.directory.list"
                    | "common.filesystem.directory.search"
                    | "common.filesystem.directory.tree"
                    | "common.filesystem.file.read_lines"
                    | "common.filesystem.text.search"
                    | "common.filesystem.file.replace"
                    | "common.filesystem.file.info"
                    | "common.desktop.screen.capture"
                    | "common.system.command.run"
                    | "common.system.application.launch"
                    | "common.system.application.status"
                    | "common.desktop.screen.observe"
                    | "common.desktop.window.focus"
                    | "common.desktop.mouse.move"
                    | "common.desktop.mouse.click"
                    | "common.desktop.mouse.drag"
                    | "common.desktop.mouse.scroll"
                    | "common.desktop.keyboard.type"
                    | "common.desktop.keyboard.press"
                    | "common.desktop.keyboard.hotkey"
                    | "common.desktop.screen.region"
                    | "common.desktop.screen.display"
                    | "common.desktop.window.list"
                    | "common.desktop.window.capture"
            )
        )
        || !matches!(
            r.error_code,
            None | Some(
                "INVALID_ARGUMENTS"
                    | "UNKNOWN_TOOL"
                    | "PATH_DENIED"
                    | "READ_LIMIT_EXCEEDED"
                    | "INVALID_UTF8"
                    | "PROGRAM_FAILED"
                    | "SESSION_UNAVAILABLE"
                    | "TARGET_CHANGED"
                    | "EDIT_CONFLICT"
                    | "PLATFORM_UNSUPPORTED"
                    | "QUEUE_FULL"
                    | "RESOURCE_BUSY"
                    | "TASK_NOT_READY"
                    | "TASK_BUSY"
                    | "CANCELLED"
                    | "TOOL_TIMEOUT"
                    | "UNKNOWN_OUTCOME"
                    | "AUDIT_UNAVAILABLE"
                    | "DEVICE_BUSY"
                    | "PROTOCOL_ERROR"
                    | "NO_ACTIVE_TOOLS"
            )
        )
    {
        return Err(Unavailable);
    }
    let timestamp = now.format(&Rfc3339).map_err(|_| Unavailable)?;
    let mut out = serde_json::to_vec(&serde_json::json!({
        "timestamp":timestamp,"level":level,"event":r.event,"device_id":device,
        "task_id":r.task_id.map(|id|id.to_string()),"request_id":r.request_id.to_string(),
        "tool_id":r.tool_id,"status":r.status,"duration_ms":r.duration_ms,
        "error_code":r.error_code,"metrics":r.metrics
    }))
    .map_err(|_| Unavailable)?;
    out.push(b'\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structured_lines_reject_undeclared_values_at_every_level() {
        for level in [Level::Trace, Level::Error] {
            let mut r = Record::new(Event::LogPathProtected);
            r.error_code = Some("PATH_DENIED");
            let now = OffsetDateTime::now_utc();
            let bytes = line("HOST", level, &r, now).unwrap();
            assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
            let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(val["event"], "LOG_PATH_PROTECTED");
            assert_eq!(val["request_id"], r.request_id.to_string());
            assert!(val["timestamp"].as_str().unwrap().ends_with('Z'));
            r.tool_id = Some("password=secret");
            assert!(line("HOST", level, &r, now).is_err());
            r.tool_id = None;
            r.error_code = Some("R1,10k");
            assert!(line("HOST", level, &r, now).is_err());
        }
    }
}
