use super::*;
use ToolError::{InvalidArguments, TargetChanged};
use mcp_platform::ui::{Element, Request};
#[derive(Default)]
pub(super) struct Snapshot {
    window: Option<Uuid>,
    elements: Vec<(Uuid, Element)>,
}
impl Snapshot {
    fn describe(&self, (id, n): &(Uuid, Element)) -> Value {
        let parent = n
            .path
            .split_last()
            .and_then(|(_, p)| self.elements.iter().find(|(_, e)| e.path == p))
            .map(|(id, _)| id);
        let mut item = json!({"element_id":id,"parent_id":parent,"role":n.role,"protected":n.protected,
            "bounds":n.bounds.map(rect),"focused":n.focused,"enabled":n.enabled,"offscreen":n.offscreen});
        if !n.protected {
            item["name"] = json!(n.name);
            item["automation_id"] = json!(n.automation_id);
            item["actions"] = json!(n.actions);
            item["selected"] = json!(n.selected);
            item["expanded"] = json!(n.expanded);
            item["toggle_state"] = json!(n.toggle);
            item["value"] = json!(n.value);
        }
        item
    }
    pub(super) fn execute(
        &mut self,
        platform: &PlatformHandle,
        ctx: &TaskContext,
        w: &Window,
        op: Op,
        a: &Value,
    ) -> Result<Value, ToolError> {
        let id = a["window_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(InvalidArguments)?;
        let stop = || ctx.cancelled();
        if op == Op::UiTree {
            *self = Self::default();
            let tree = platform
                .ui_tree(
                    w,
                    a["max_nodes"].as_u64().unwrap_or(100) as usize,
                    a["depth"].as_u64().unwrap_or(8) as usize,
                    &stop,
                )
                .map_err(error)?;
            self.window = Some(id);
            self.elements = tree
                .nodes
                .into_iter()
                .map(|e| (Uuid::new_v4(), e))
                .collect();
            let nodes = self
                .elements
                .iter()
                .map(|e| self.describe(e))
                .collect::<Vec<_>>();
            return Ok(json!({"elements":nodes,"truncated":tree.truncated}));
        }
        if self.window != Some(id) {
            return Err(TargetChanged);
        }
        if op == Op::UiSearch {
            let q = a["query"].as_str().unwrap_or_default().to_lowercase();
            let role = a["role"].as_str().unwrap_or_default();
            if q.is_empty() && role.is_empty() {
                return Err(InvalidArguments);
            }
            let nodes = self
                .elements
                .iter()
                .filter(|(_, n)| {
                    !n.protected
                        && (role.is_empty() || n.role.eq_ignore_ascii_case(role))
                        && (n.name.to_lowercase().contains(&q)
                            || n.automation_id.to_lowercase().contains(&q))
                })
                .take(a["limit"].as_u64().unwrap_or(20) as usize)
                .map(|n| self.describe(n))
                .collect::<Vec<_>>();
            return Ok(json!({"elements":nodes}));
        }
        let key: Uuid = a["element_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(InvalidArguments)?;
        let entry = self
            .elements
            .iter()
            .find(|(eid, _)| *eid == key)
            .ok_or(TargetChanged)?;
        let node = &entry.1;
        if node.protected {
            return Err(ToolError::PathDenied);
        }
        match op {
            Op::UiExpand => {
                let children = self
                    .elements
                    .iter()
                    .filter(|(_, n)| {
                        n.path.len() == node.path.len() + 1 && n.path.starts_with(&node.path)
                    })
                    .map(|e| self.describe(e))
                    .collect::<Vec<_>>();
                Ok(json!({"elements":children}))
            }
            Op::UiInspect => Ok(self.describe(entry)),
            Op::UiRead => {
                let s = platform
                    .ui_call(w, node, Request::Text, &stop)
                    .map_err(error)?;
                let at = a["offset"].as_u64().unwrap_or(0) as usize;
                let len = a["length"].as_u64().unwrap_or(4096) as usize;
                let text = s.chars().skip(at).take(len).collect::<String>();
                Ok(
                    json!({"text":text,"available_chars":s.chars().count(),"limit_reached":s.encode_utf16().count()>=65536}),
                )
            }
            Op::UiAction => {
                let kind = a["action"].as_str().ok_or(InvalidArguments)?;
                let text = a["text"].as_str();
                let value = a["value"].as_f64();
                if (kind == "set_text") != text.is_some()
                    || (kind == "set_value") != value.is_some()
                {
                    return Err(InvalidArguments);
                }
                if !w.focused || !node.enabled || node.offscreen || !node.actions.contains(&kind) {
                    return Err(TargetChanged);
                }
                let node = node.clone();
                *self = Self::default();
                platform
                    .ui_call(w, &node, Request::Action { kind, text, value }, &stop)
                    .map_err(error)?;
                Ok(json!({"dispatched":true,"refresh_required":true}))
            }
            _ => Err(InvalidArguments),
        }
    }
}
