//! Hold native operations open while other requests use the same MCP connection.
use super::*;
use mcp_registry::{Input, Operation, TaskContext, Tool, ToolOutput, ToolSpec, ValidatedArgs};
use std::sync::mpsc;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

type Release = mpsc::Sender<()>;
struct Gated {
    spec: ToolSpec,
    gate: UnboundedSender<Release>,
    delegate: Option<Arc<dyn Tool>>,
}
impl Tool for Gated {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let (release, stop) = mpsc::channel();
        self.gate.send(release).unwrap();
        stop.recv_timeout(Duration::from_secs(12)).unwrap();
        if let Some(tool) = &self.delegate {
            return tool.execute(ctx, args);
        }
        Ok(ToolOutput::Data(json!({"captured":true})))
    }
}

struct Read(Arc<dyn Tool>);
impl Tool for Read {
    fn spec(&self) -> &ToolSpec {
        self.0.spec()
    }
    fn execute(&self, c: &TaskContext, a: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        self.0.execute(c, a)
    }
}
const SCREEN: &str = "common__desktop__screen__capture";
const EDIT: &str = "common__filesystem__file__edit";

async fn setup() -> (
    tempfile::TempDir,
    Client,
    UnboundedReceiver<Release>,
    [Value; 3],
) {
    let (dir, mut cfg, real) = fixture();
    cfg.scheduler.max_concurrent_tasks = 3;
    cfg.platform.desktop.backend = mcp_config::Backend::Auto;
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    for file in ["a", "b"] {
        std::fs::write(project.join(file), "old").unwrap()
    }
    let common = &mut cfg.modules.common;
    common.read_roots.push(project.clone());
    common.workspace_root = Some(project);
    common.functions.extend([
        "desktop.screen.capture".into(),
        "filesystem.file.edit".into(),
    ]);
    let mut registry = ToolRegistry::default();
    let (gate, entered) = unbounded_channel();
    registry.register(Read(real.get(READ).unwrap())).unwrap();
    for (id, input, read_only, delegate) in [
        ("common.desktop.screen.capture", Input::Screen, true, None),
        (
            Operation::Edit.id(),
            Input::Operation(Operation::Edit),
            false,
            real.get(EDIT),
        ),
    ] {
        registry
            .register(Gated {
                spec: ToolSpec {
                    id,
                    input,
                    read_only,
                    description: "gated",
                    timeout: Duration::from_secs(20),
                    output_schema: json!({"type":"object"}),
                },
                gate: gate.clone(),
                delegate,
            })
            .unwrap();
    }
    let log = Arc::new(TestLog::default());
    let mut client = Client::connect(Router::new(&cfg, &registry, log.clone()).unwrap(), log).await;
    let mut ids = [Value::Null, Value::Null, Value::Null];
    for id in &mut ids {
        let r = client.call("task_create", json!({})).await;
        assert_eq!(r["result"]["structuredContent"]["state"], "ready");
        *id = r["result"]["structuredContent"]["task_id"].clone();
    }
    (dir, client, entered, ids)
}
async fn hold(
    c: &mut Client,
    rx: &mut UnboundedReceiver<Release>,
    seq: u32,
    name: &str,
    args: Value,
) -> Release {
    c.send(json!({"jsonrpc":"2.0","id":seq,"method":"tools/call","params":{"name":name,"arguments":args}})).await;
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn a11_desktop_is_exclusive_while_file_read_completes() {
    let (_dir, mut client, mut rx, [a, b, c]) = setup().await;
    let release = hold(&mut client, &mut rx, 101, SCREEN, json!({"task_id":a})).await;
    let conflict = client.call(SCREEN, json!({"task_id":b})).await;
    assert_eq!(
        conflict["result"]["structuredContent"]["code"],
        "RESOURCE_BUSY"
    );
    let read = client
        .call(READ, json!({"task_id":c,"root_index":0,"path":"bom.txt"}))
        .await;
    assert_eq!(read["result"]["structuredContent"]["text"], "R1,10k");
    release.send(()).unwrap();
    assert_eq!(client.receive().await["id"], 101);
    assert_eq!(
        client.call(SCREEN, json!({"task_id":b})).await["result"]["structuredContent"]["code"],
        "RESOURCE_BUSY"
    );
    client.call("task_finish", json!({"task_id":a})).await;
    hold(&mut client, &mut rx, 102, SCREEN, json!({"task_id":b}))
        .await
        .send(())
        .unwrap();
    assert_eq!(client.receive().await["id"], 102);
}

#[tokio::test]
async fn a12_two_write_paths_share_one_project_with_no_partial_claims() {
    let (dir, mut client, mut rx, [a, b, c]) = setup().await;
    let first = hold(
        &mut client,
        &mut rx,
        201,
        EDIT,
        json!({"task_id":a,"name":"a","text":"A"}),
    )
    .await;
    let edit = json!({"task_id":b,"name":"b","text":"B"});
    let busy = client.call(EDIT, edit.clone()).await;
    assert_eq!(busy["result"]["structuredContent"]["code"], "RESOURCE_BUSY");
    assert!(rx.try_recv().is_err());
    assert_eq!(std::fs::read(dir.path().join("project/b")).unwrap(), b"old");
    let busy = client
        .call(READ, json!({"task_id":c,"root_index":1,"path":"a"}))
        .await;
    assert_eq!(busy["result"]["structuredContent"]["code"], "RESOURCE_BUSY");
    let ok = client
        .call(READ, json!({"task_id":b,"root_index":0,"path":"bom.txt"}))
        .await;
    assert_eq!(ok["result"]["structuredContent"]["text"], "R1,10k");
    first.send(()).unwrap();
    assert_eq!(client.receive().await["id"], 201);
    hold(&mut client, &mut rx, 202, EDIT, edit)
        .await
        .send(())
        .unwrap();
    assert_eq!(client.receive().await["id"], 202);
    for file in ["a", "b"] {
        assert_eq!(
            std::fs::read_to_string(dir.path().join("project").join(file)).unwrap(),
            file.to_uppercase()
        );
    }
}

#[tokio::test]
async fn cancellation_targets_the_earlier_request_without_releasing_the_later_one() {
    let (_dir, mut client, mut rx, [a, b, c]) = setup().await;
    let screen = hold(&mut client, &mut rx, 301, SCREEN, json!({"task_id":a})).await;
    let edit = hold(
        &mut client,
        &mut rx,
        302,
        EDIT,
        json!({"task_id":b,"name":"a","text":"done"}),
    )
    .await;
    client.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":301,"reason":"test"}})).await;
    // rmcp suppresses the response to a cancelled MCP request. Observe the
    // task over the management channel while both native workers are held.
    for _ in 0..100 {
        let state = client.call("task_status", json!({"task_id":a})).await;
        if state["result"]["structuredContent"]["state"] == "draining" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for (task, state) in [(&a, "draining"), (&b, "running")] {
        assert_eq!(
            client.call("task_status", json!({"task_id":task})).await["result"]["structuredContent"]
                ["state"],
            state
        );
    }
    assert_eq!(
        client.call(SCREEN, json!({"task_id":c})).await["result"]["structuredContent"]["code"],
        "RESOURCE_BUSY"
    );
    screen.send(()).unwrap();
    edit.send(()).unwrap();
    let done = client.receive().await;
    assert_eq!(done["id"], 302);
    assert_ne!(done["result"]["isError"], true);
}
