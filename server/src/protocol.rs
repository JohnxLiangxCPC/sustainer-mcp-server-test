use base64::{Engine, engine::general_purpose::STANDARD};
use mcp_registry::{ToolError, ToolOutput};
use mcp_router::{MANAGEMENT, Output, Reply, Router};
use rmcp::{RoleServer, ServerHandler, model::*, service::RequestContext};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub struct Service {
    pub owner: Uuid,
    pub router: Arc<Router>,
}

fn management(name: &'static str) -> Tool {
    let mut schema = json!({"type":"object","properties":{},"additionalProperties":false});
    if name != "task_create" {
        schema["properties"]["task_id"] = json!({"type":"string","format":"uuid"});
        schema["required"] = json!(["task_id"]);
    }
    let description = match name {
        "task_create" => "Acquire or queue a workstation task.",
        "task_finish" => "Release a ready task after cleanup.",
        "task_cancel" => "Cancel a task and wait for safe cleanup.",
        _ => "Query a task without extending its deadlines.",
    };
    Tool::new(name, description, schema.as_object().unwrap().clone())
}

fn response(reply: Reply) -> Result<CallToolResponse, ErrorData> {
    let mut result = match reply.result {
        Ok(Output::Task(t)) => CallToolResult::structured(json!(t)),
        Ok(Output::Application(ToolOutput::Data(data))) => CallToolResult::structured(data),
        Ok(Output::Application(ToolOutput::Text(text))) => {
            let mut out = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
            out.structured_content = Some(json!({"text":text,"bytes":text.len()}));
            out
        }
        Ok(Output::Application(ToolOutput::Picture { bytes, mime, data })) => {
            let mut out =
                CallToolResult::success(vec![ContentBlock::image(STANDARD.encode(bytes), mime)]);
            out.structured_content = Some(data);
            out
        }
        Ok(Output::Application(ToolOutput::Image { png, width, height })) => {
            let mut out = CallToolResult::success(vec![ContentBlock::image(
                STANDARD.encode(png),
                "image/png",
            )]);
            out.structured_content = Some(json!({"width":width,"height":height}));
            out
        }
        Err(ToolError::UnknownTool) => {
            return Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                "Unknown tool",
                None,
            ));
        }
        Err(ToolError::InvalidArguments) => {
            return Err(ErrorData::invalid_params(
                "Invalid tool arguments or task",
                None,
            ));
        }
        Err(e) => {
            let message = match e {
                ToolError::ProgramFailed => "The approved program could not run.",
                ToolError::TargetChanged => {
                    "The target changed. Read the file or observe the desktop again."
                }
                ToolError::EditConflict => {
                    "The original text must match exactly once. Read the current lines and include more context."
                }
                ToolError::PathDenied | ToolError::Protected => "Access to this file is denied.",
                ToolError::ReadLimitExceeded => "The file exceeds the configured read limit.",
                ToolError::InvalidUtf8 => "Expected UTF-8 text without binary data.",
                ToolError::QueueFull => "The workstation queue is full.",
                ToolError::TaskNotReady => "The task is not ready. Check task_status.",
                ToolError::TaskBusy => "The task is running. Check task_status.",
                ToolError::ResourceBusy => "The resource is busy.",
                ToolError::Timeout => {
                    "The operation timed out. Check workstation state before continuing."
                }
                ToolError::Cancelled => "The task was cancelled.",
                ToolError::AuditUnavailable => {
                    "Audit storage is unavailable. Contact the administrator."
                }
                ToolError::SessionUnavailable | ToolError::PlatformUnsupported => {
                    "The desktop session is unavailable."
                }
                _ => "The outcome is unknown. Inspect the workstation before continuing.",
            };
            let mut out = CallToolResult::error(vec![ContentBlock::text(message)]);
            out.structured_content = Some(
                json!({"code":e.code(),"retryable":e.retryable(),"request_id":reply.request_id.to_string()}),
            );
            out
        }
    };
    if reply.audit_failed {
        result.meta=Some(MetaObject([("sustainer/audit".to_string(),json!({"code":"AUDIT_UNAVAILABLE","request_id":reply.request_id.to_string(),"retryable":false}))].into_iter().collect()));
    }
    Ok(result.into())
}

impl ServerHandler for Service {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        )
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let router = self.router.clone();
        let specs = tokio::task::spawn_blocking(move || router.tools())
            .await
            .map_err(|_| ErrorData::internal_error("Discovery failed", None))?;
        let mut tools: Vec<_> = MANAGEMENT.into_iter().map(management).collect();
        for handle in specs {
            let spec = handle.spec();
            let mut tool = Tool::new(
                spec.name(),
                spec.description,
                self.router.input_schema(spec).as_object().unwrap().clone(),
            )
            .with_annotations(
                ToolAnnotations::default()
                    .read_only(spec.read_only)
                    .destructive(!spec.read_only),
            );
            tool.output_schema = spec.output_schema.as_object().cloned().map(Arc::new);
            tools.push(tool);
        }
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(ListToolsResult::with_all_items(tools))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let owner = self.owner;
        let router = self.router.clone();
        let name = request.name;
        let control = Arc::new(mcp_router::CallControl::default());
        let worker_control = Arc::clone(&control);
        let mut worker = tokio::task::spawn_blocking(move || {
            router.call_controlled(owner, &name, &args, &worker_control)
        });
        let mut polling = tokio::time::interval(std::time::Duration::from_millis(100));
        let mut cancelled = false;
        loop {
            let cancel = tokio::select! {
                reply=&mut worker=>return response(reply.map_err(|_|ErrorData::internal_error("Worker unavailable",None))?),
                _=ctx.ct.cancelled(), if !cancelled=>{cancelled=true; true},
                _=polling.tick()=>false,
            };
            if let Some(reply) = self.router.interruption(owner, &control, cancel) {
                // The blocking worker owns terminal audit and cleanup even after
                // the caller has been told its deadline or cancellation took effect.
                return response(reply);
            }
        }
    }
}
