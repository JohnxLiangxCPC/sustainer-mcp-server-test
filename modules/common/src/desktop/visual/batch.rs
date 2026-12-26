//! Ordered physical inputs. Validate every member before consuming the observation.
use super::*;
use ToolError::{InvalidArguments, TargetChanged, UnknownOutcome};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub(super) struct Viewport {
    pub bounds: Rect,
    pub width: u32,
    pub height: u32,
    pub window: Value,
}
impl Viewport {
    fn project(&self, p: Point) -> Result<Point, ToolError> {
        fn axis(n: i32, size: u32, start: i32, span: i32) -> Result<i32, ToolError> {
            if n < 0 || n as u32 >= size {
                return Err(InvalidArguments);
            }
            // Aim for the middle of each downsampled pixel.
            let delta = (2 * n as i64 + 1) * span as i64 / (2 * size as i64);
            start.checked_add(delta as i32).ok_or(InvalidArguments)
        }
        Ok(Point {
            x: axis(p.x, self.width, self.bounds.x, self.bounds.width)?,
            y: axis(p.y, self.height, self.bounds.y, self.bounds.height)?,
        })
    }
}

struct Reply {
    key: Uuid,
    hash: [u8; 32],
    output: Result<ToolOutput, ToolError>,
}

pub(super) fn once(
    ctx: &TaskContext,
    args: &Value,
    run: impl FnOnce() -> Result<ToolOutput, ToolError>,
) -> Result<ToolOutput, ToolError> {
    let Some(id) = args["idempotency_key"].as_str() else {
        return run();
    };
    let key = id.parse().map_err(|_| InvalidArguments)?;
    let hash: [u8; 32] =
        Sha256::digest(serde_json::to_vec(args).map_err(|_| InvalidArguments)?).into();
    ctx.with_state(|last: &mut Option<Reply>| {
        if let Some(prior) = last
            && prior.key == key
        {
            return if prior.hash == hash {
                prior.output.clone()
            } else {
                Err(InvalidArguments)
            };
        }
        let result = run();
        // Only retain the last keyed result. Never repeat side effects on a
        // lost response, even when the image was too large for the cache.
        let output = match &result {
            Ok(ToolOutput::Picture { bytes, .. }) if bytes.len() > 8 * 1024 * 1024 => {
                Err(UnknownOutcome)
            }
            _ => result.clone(),
        };
        *last = Some(Reply { key, hash, output });
        result
    })
}

fn plan(
    ctx: &TaskContext,
    seen: &mut Observations,
    w: &Window,
    desktop: Rect,
    args: &Value,
) -> Result<Vec<Action>, ToolError> {
    if args.get("capture_id").is_some() != (args["space"] == "capture_px") {
        return Err(InvalidArguments);
    }
    let view = match args["space"].as_str() {
        Some("capture_px") => {
            let view = resolve(&mut seen.views, ctx, &args["capture_id"], false)?;
            if !view.window.is_null() && view.window != args["window_id"] {
                return Err(TargetChanged);
            }
            Some(view)
        }
        Some("window_px") => Some(Viewport {
            bounds: w.bounds,
            width: w.bounds.width as u32,
            height: w.bounds.height as u32,
            window: Value::Null,
        }),
        _ => None,
    };
    let project = |p: &mut Point| -> Result<(), ToolError> {
        if let Some(v) = &view {
            *p = v.project(*p)?
        }
        if !w.bounds.contains(*p) || !desktop.contains(*p) {
            return Err(InvalidArguments);
        }
        Ok(())
    };
    let mut result = vec![];
    let mut delay = 0;
    for step in args["actions"].as_array().ok_or(InvalidArguments)? {
        let mut action = input(Op::batch_action(step).ok_or(InvalidArguments)?, step)?;
        match &mut action {
            Action::Click(p, ..) | Action::Move(p) | Action::Scroll(p, ..) => project(p)?,
            Action::Drag {
                start,
                end,
                duration_ms,
                ..
            } => {
                project(start)?;
                project(end)?;
                delay += *duration_ms;
            }
            Action::Keys(_, ms) => delay += *ms,
            Action::Text(_) => {}
        }
        if delay > 15000 {
            return Err(InvalidArguments);
        }
        action.validate().map_err(error)?;
        result.push(action);
    }
    Ok(result)
}

impl Visual {
    pub(super) fn batch(
        &self,
        ctx: &TaskContext,
        seen: &mut Observations,
        args: &Value,
        programs: &[PathBuf],
    ) -> Result<ToolOutput, ToolError> {
        let scene = self.platform.scene().map_err(error)?;
        let w = resolve(&mut seen.windows, ctx, &args["window_id"], false)?;
        if !w.focused || !approved(&w, programs) || !scene.windows.contains(&w) {
            return Err(TargetChanged);
        }
        let actions = plan(ctx, seen, &w, scene.desktop, args)?;
        seen.windows.clear();
        seen.ui = Default::default();
        seen.views.clear();
        let mut accepted = Vec::new();
        for action in actions {
            if ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            let n = self
                .platform
                .act(&w, &action, &|| ctx.cancelled())
                .map_err(|e| {
                    if accepted.is_empty() {
                        error(e)
                    } else {
                        UnknownOutcome
                    }
                })?;
            accepted.push(n);
        }
        let mut data = json!({"completed":accepted.len(),"accepted_events":accepted});
        if args["capture_after"] != true {
            return Ok(ToolOutput::Data(data));
        }
        // A recapture failure is never an invitation to repeat the inputs.
        if ctx.cancelled() {
            return Err(UnknownOutcome);
        }
        let fresh = self.platform.scene().map_err(|_| UnknownOutcome)?;
        let current = fresh
            .windows
            .into_iter()
            .find(|v| {
                v.native == w.native
                    && v.pid == w.pid
                    && v.created == w.created
                    && v.executable == w.executable
                    && v.focused
            })
            .ok_or(UnknownOutcome)?;
        let crop = fresh
            .desktop
            .intersect(current.bounds)
            .ok_or(UnknownOutcome)?;
        if i64::from(crop.width) * i64::from(crop.height) > 32_000_000 {
            return Err(UnknownOutcome);
        }
        let target = Reference::new(ctx, current);
        data["window_id"] = json!(target.id);
        let result = self
            .picture(ctx, seen, crop, args, data)
            .map_err(|_| UnknownOutcome)?;
        if !self
            .platform
            .scene()
            .map_err(|_| UnknownOutcome)?
            .windows
            .contains(&target.target)
        {
            seen.views.clear();
            return Err(UnknownOutcome);
        }
        seen.windows.push(target);
        Ok(result)
    }
}

#[test]
fn pixel_centers_shift_and_scale_from_a_negative_origin() {
    let v = Viewport {
        bounds: Rect {
            x: -100,
            y: 10,
            width: 200,
            height: 80,
        },
        width: 100,
        height: 40,
        window: Value::Null,
    };
    assert_eq!(v.project(Point { x: 0, y: 0 }), Ok(Point { x: -99, y: 11 }));
    assert_eq!(
        v.project(Point { x: 99, y: 39 }),
        Ok(Point { x: 99, y: 89 })
    );
    assert_eq!(v.project(Point { x: 100, y: 39 }), Err(InvalidArguments));
}
