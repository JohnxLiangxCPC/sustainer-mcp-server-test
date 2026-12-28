//! Short-lived references bind each operation to a task and a native generation.
mod batch;
mod semantic;
use super::error;
use mcp_platform::{
    DesktopCapability, Display, PlatformHandle, Window,
    input::{Action, Button, Point, Rect},
};
use mcp_registry::{
    Input, Operation as Op, RegistryError, TaskContext, Tool, ToolError, ToolOutput, ToolRegistry,
    ToolSpec, ValidatedArgs,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(30);
struct Reference<T> {
    id: Uuid,
    owner: Uuid,
    observed: Instant,
    target: T,
}
impl<T> Reference<T> {
    fn new(ctx: &TaskContext, target: T) -> Self {
        Self {
            id: Uuid::new_v4(),
            owner: ctx.instance(),
            observed: Instant::now(),
            target,
        }
    }
}
fn resolve<T: Clone>(
    refs: &mut Vec<Reference<T>>,
    ctx: &TaskContext,
    id: &Value,
    consume: bool,
) -> Result<T, ToolError> {
    let id = id
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or(ToolError::InvalidArguments)?;
    refs.retain(|r| r.observed.elapsed() < TTL);
    let index = refs
        .iter()
        .position(|r| r.id == id && r.owner == ctx.instance())
        .ok_or(ToolError::TargetChanged)?;
    Ok(if consume {
        refs.swap_remove(index).target
    } else {
        refs[index].target.clone()
    })
}

#[derive(Default)]
struct Observations {
    displays: Vec<Reference<Display>>,
    windows: Vec<Reference<Window>>,
    ui: semantic::Snapshot,
    views: Vec<Reference<batch::Viewport>>,
}
struct Visual {
    spec: ToolSpec,
    op: Op,
    platform: PlatformHandle,
    observed: Arc<Mutex<Observations>>,
}
pub(crate) fn register(r: &mut ToolRegistry, p: PlatformHandle) -> Result<(), RegistryError> {
    let observed = Arc::new(Mutex::new(Observations::default()));
    for &op in Op::ALL {
        if op.process() || op.workspace() {
            continue;
        }
        let output_schema = if matches!(op, Op::Region | Op::Display | Op::Capture) {
            json!({"type":"object","required":["width","height"],"properties":{"width":{"type":"integer"},"height":{"type":"integer"}}})
        } else {
            json!({"type":"object"})
        };
        r.register(Visual {
            spec: ToolSpec {
                id: op.id(),
                description: op.description(),
                read_only: !op.mutates(),
                timeout: Duration::from_secs(30),
                input: Input::Operation(op),
                output_schema,
            },
            op,
            platform: p.clone(),
            observed: Arc::clone(&observed),
        })?;
    }
    Ok(())
}
fn rect(r: Rect) -> Value {
    json!({"x":r.x,"y":r.y,"width":r.width,"height":r.height})
}
fn approved(w: &Window, paths: &[PathBuf]) -> bool {
    paths.iter().any(|p| {
        p.to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&w.executable))
    })
}
fn int(args: &Value, k: &str) -> i32 {
    args[k].as_i64().expect("validated integer") as i32
}

fn input(op: Op, args: &Value) -> Result<Action, ToolError> {
    let start = || Point {
        x: int(args, "x"),
        y: int(args, "y"),
    };
    let number = |k: &str, default: u32| args[k].as_u64().map(|v| v as u32).unwrap_or(default);
    let button = match args["button"].as_str() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    };
    Ok(match op {
        Op::Move => Action::Move(start()),
        Op::Click => Action::Click(start(), button, number("count", 1) as u8),
        Op::Drag => Action::Drag {
            start: start(),
            end: Point {
                x: int(args, "end_x"),
                y: int(args, "end_y"),
            },
            button,
            steps: number("steps", 16) as u16,
            duration_ms: number("duration_ms", 0),
        },
        Op::Scroll => Action::Scroll(
            start(),
            args["horizontal"].as_bool().unwrap_or(false),
            int(args, "amount"),
        ),
        Op::Type => Action::Text(
            args["text"]
                .as_str()
                .ok_or(ToolError::InvalidArguments)?
                .into(),
        ),
        Op::Press => Action::Keys(
            vec![
                args["key"]
                    .as_str()
                    .ok_or(ToolError::InvalidArguments)?
                    .into(),
            ],
            number("hold_ms", 0),
        ),
        Op::Hotkey => Action::Keys(
            args["keys"]
                .as_array()
                .ok_or(ToolError::InvalidArguments)?
                .iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .collect(),
            0,
        ),
        _ => return Err(ToolError::InvalidArguments),
    })
}

impl Tool for Visual {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn available(&self) -> Result<(), ToolError> {
        self.platform
            .require(if self.op.ui() {
                DesktopCapability::Semantic
            } else if self.op.mutates() {
                DesktopCapability::PhysicalInput
            } else {
                DesktopCapability::Visual
            })
            .map_err(error)
    }
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::Desktop { op, args, programs } = args else {
            return Err(ToolError::InvalidArguments);
        };
        if op != self.op {
            return Err(ToolError::InvalidArguments);
        }
        if ctx.cancelled() {
            return Err(ToolError::Cancelled);
        }
        let mut seen = self
            .observed
            .lock()
            .map_err(|_| ToolError::UnknownOutcome)?;
        if op == Op::Actions {
            return batch::once(ctx, &args, || self.batch(ctx, &mut seen, &args, &programs));
        }
        let scene = self.platform.scene().map_err(error)?;
        let crop = match op {
            Op::UiTree
            | Op::UiSearch
            | Op::UiExpand
            | Op::UiInspect
            | Op::UiRead
            | Op::UiAction => {
                let w = resolve(&mut seen.windows, ctx, &args["window_id"], op.mutates())?;
                if !approved(&w, &programs) || !scene.windows.contains(&w) {
                    return Err(ToolError::TargetChanged);
                }
                if op.mutates() {
                    seen.views.clear();
                    seen.windows.clear()
                }
                return seen
                    .ui
                    .execute(&self.platform, ctx, &w, op, &args)
                    .map(ToolOutput::Data);
            }
            Op::Actions
            | Op::SessionCreate
            | Op::SessionList
            | Op::SessionClose
            | Op::Execute
            | Op::Async
            | Op::Output
            | Op::JobStatus
            | Op::Cancel
            | Op::GetDir
            | Op::SetDir
            | Op::UploadBegin
            | Op::UploadChunk
            | Op::UploadFinish
            | Op::UploadAbort
            | Op::Download
            | Op::Digest
            | Op::Create
            | Op::Edit
            | Op::Copy
            | Op::Rename
            | Op::List
            | Op::Search
            | Op::Tree
            | Op::ReadLines
            | Op::TextSearch
            | Op::ProjectCreate
            | Op::ApplyChanges
            | Op::Replace
            | Op::Info
            | Op::Launch
            | Op::Status
            | Op::Run => {
                return Err(ToolError::InvalidArguments);
            }
            Op::Observe => {
                seen.displays = scene
                    .displays
                    .into_iter()
                    .map(|d| Reference::new(ctx, d))
                    .collect();
                let list=seen.displays.iter().map(|r|json!({"display_id":r.id.to_string(),"bounds":rect(r.target.bounds),"primary":r.target.primary,"dpi":r.target.dpi})).collect::<Vec<_>>();
                return Ok(ToolOutput::Data(
                    json!({"displays":list,"desktop":rect(scene.desktop),"cursor":{"x":scene.cursor.x,"y":scene.cursor.y}}),
                ));
            }
            Op::Windows => {
                seen.views.clear();
                seen.ui = Default::default();
                seen.windows = scene
                    .windows
                    .into_iter()
                    .filter(|w| approved(w, &programs))
                    .map(|w| Reference::new(ctx, w))
                    .collect();
                let list=seen.windows.iter().map(|r|json!({"window_id":r.id.to_string(),"bounds":rect(r.target.bounds),"kind":r.target.kind,"title":r.target.title,"focused":r.target.focused,"dpi":r.target.dpi})).collect::<Vec<_>>();
                return Ok(ToolOutput::Data(
                    json!({"windows":list,"expires_in_ms":TTL.as_millis()}),
                ));
            }
            Op::Region => Rect {
                x: int(&args, "x"),
                y: int(&args, "y"),
                width: int(&args, "width"),
                height: int(&args, "height"),
            },
            Op::Display => {
                let display = resolve(&mut seen.displays, ctx, &args["display_id"], false)?;
                if !scene.displays.contains(&display) {
                    return Err(ToolError::TargetChanged);
                }
                display.bounds
            }
            Op::Focus
            | Op::Click
            | Op::Drag
            | Op::Scroll
            | Op::Move
            | Op::Type
            | Op::Press
            | Op::Hotkey => {
                let w = resolve(&mut seen.windows, ctx, &args["window_id"], true)?;
                if !approved(&w, &programs) || !scene.windows.contains(&w) {
                    return Err(ToolError::TargetChanged);
                }
                // Any change invalidates sibling window references from this observation.
                seen.views.clear();
                seen.windows.clear();
                seen.ui = Default::default();
                if ctx.cancelled() {
                    return Err(ToolError::Cancelled);
                }
                if op == Op::Focus {
                    self.platform.focus(&w).map_err(error)?;
                    return Ok(ToolOutput::Data(json!({"focused":true})));
                }
                if !w.focused {
                    return Err(ToolError::TargetChanged);
                }
                let action = input(op, &args)?;
                let accepted = self
                    .platform
                    .act(&w, &action, &|| ctx.cancelled())
                    .map_err(error)?;
                return Ok(ToolOutput::Data(json!({"accepted_events":accepted})));
            }
            Op::Capture => {
                let w = resolve(&mut seen.windows, ctx, &args["window_id"], false)?;
                if !scene.windows.contains(&w) || !approved(&w, &programs) {
                    return Err(ToolError::TargetChanged);
                }
                scene
                    .desktop
                    .intersect(w.bounds)
                    .ok_or(ToolError::TargetChanged)?
            }
        };
        if scene.desktop.intersect(crop) != Some(crop)
            || i64::from(crop.width) * i64::from(crop.height) > 32_000_000
        {
            return Err(ToolError::InvalidArguments);
        }
        if ctx.cancelled() {
            return Err(ToolError::Cancelled);
        }
        let output = self.picture(
            ctx,
            &mut seen,
            crop,
            &args,
            json!({"window_id":args["window_id"]}),
        )?;
        if op == Op::Capture {
            let w = resolve(&mut seen.windows, ctx, &args["window_id"], false)?;
            if !self.platform.scene().map_err(error)?.windows.contains(&w) {
                return Err(ToolError::TargetChanged);
            }
        }
        Ok(output)
    }
}

impl Visual {
    fn picture(
        &self,
        ctx: &TaskContext,
        seen: &mut Observations,
        crop: Rect,
        args: &Value,
        mut data: Value,
    ) -> Result<ToolOutput, ToolError> {
        let options = mcp_platform::CaptureOptions {
            jpeg: args["format"] == "jpeg",
            max_width: args["max_width"].as_u64().map(|n| n as u32),
            cursor: args["cursor"].as_bool().unwrap_or(false),
        };
        let image = self.platform.render_rect(crop, options).map_err(error)?;
        let view = Reference::new(
            ctx,
            batch::Viewport {
                bounds: crop,
                width: image.width,
                height: image.height,
                window: data["window_id"].clone(),
            },
        );
        data["capture_id"] = json!(view.id);
        seen.views = vec![view];
        data["width"] = json!(image.width);
        data["height"] = json!(image.height);
        data["bounds"] = rect(crop);
        let mime = if options.jpeg {
            "image/jpeg"
        } else {
            "image/png"
        };
        Ok(ToolOutput::Picture {
            bytes: image.bytes,
            mime,
            data,
        })
    }
}

#[test]
fn expiry_and_replay_require_a_fresh_observation() {
    let task = TaskContext::new(Uuid::new_v4());
    let mut items = vec![Reference::new(&task, 1), Reference::new(&task, 2)];
    items[0].observed -= TTL;
    let expired = json!(items[0].id.to_string());
    let current = json!(items[1].id.to_string());
    assert_eq!(
        resolve(&mut items, &task, &expired, false),
        Err(ToolError::TargetChanged)
    );
    let requeued = TaskContext::new(task.id);
    assert_eq!(
        resolve(&mut items, &requeued, &current, false),
        Err(ToolError::TargetChanged)
    );
    assert_eq!(resolve(&mut items, &task, &current, true), Ok(2));
    assert_eq!(
        resolve(&mut items, &task, &current, true),
        Err(ToolError::TargetChanged)
    );
}
