use super::*;
use serde_json::{Value, json};
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

#[derive(Default)]
struct TestLog(Mutex<Vec<(Stream, Record)>>);
impl Journal for TestLog {
    fn record(&self, s: Stream, r: Record) -> mcp_logging::Result<()> {
        self.0.lock().unwrap().push((s, r));
        Ok(())
    }
}

fn config() -> Config {
    #[cfg(windows)]
    let text = include_str!("../../examples/windows.toml");
    #[cfg(not(windows))]
    let text = include_str!("../../config.toml");
    Config::parse(text).unwrap()
}

struct Client(BufReader<DuplexStream>);
impl Client {
    async fn send(&mut self, msg: Value) {
        self.0
            .get_mut()
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn receive(&mut self) -> Value {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), self.0.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}))
            .await;
        let response = self.receive().await;
        assert_eq!(response["id"], 7);
        response
    }
    async fn call(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
    async fn connect(router: Router, log: Arc<dyn Journal>) -> Self {
        let (client, server) = tokio::io::duplex(8192);
        let (input, output) = tokio::io::split(server);
        tokio::spawn(serve(Arc::new(router), log, input, output));
        let mut client = Self(BufReader::new(client));
        let init=client.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}})).await;
        assert!(
            init["result"]["capabilities"]["tools"].is_object(),
            "{init}"
        );
        client
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        client
    }
}

#[tokio::test]
async fn management_and_malformed_frames_over_stdio() {
    let mut cfg = config();
    cfg.modules.common.enabled = false;
    let log = Arc::new(TestLog::default());
    let router = Router::new(&cfg, &ToolRegistry::default(), log.clone()).unwrap();
    let mut client = Client::connect(router, log.clone()).await;
    client
        .0
        .get_mut()
        .write_all(b"{password=secret\n")
        .await
        .unwrap();
    let err = client.receive().await;
    assert_eq!(err["error"]["code"], -32700);
    assert!(!err.to_string().contains("secret"));
    assert!(
        log.0
            .lock()
            .unwrap()
            .iter()
            .any(|(_, r)| r.event == Event::ProtocolRejected)
    );
    let list = client.rpc("tools/list", json!({})).await;
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["task_cancel", "task_create", "task_finish", "task_status"]
    );
    for name in ["common__filesystem__file__read", "delete_logs"] {
        assert_eq!(client.call(name, json!({})).await["error"]["code"], -32601);
    }
    assert_eq!(
        client.call("task_create", json!({"user_id":"admin"})).await["error"]["code"],
        -32602
    );
    let a = client.call("task_create", json!({})).await;
    let id = &a["result"]["structuredContent"]["task_id"];
    assert!(id.is_string(), "{a}");
    for _ in 0..2 {
        let reply = client.call("task_finish", json!({"task_id":id})).await;
        assert_eq!(reply["result"]["structuredContent"]["state"], "completed");
    }
}

const READ: &str = "common__filesystem__file__read";

fn fixture() -> (tempfile::TempDir, Config, ToolRegistry) {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.logging.directory = tmp.path().join("logs");
    std::fs::create_dir(&cfg.logging.directory).unwrap();
    let root = tmp.path().join("input");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("bom.txt"), "R1,10k").unwrap();
    std::fs::write(root.join("large"), "R1,10k!").unwrap();
    std::fs::write(root.join("binary"), [0xff]).unwrap();
    cfg.modules.common.read_roots = vec![root];
    cfg.modules.common.max_read_bytes = Some(6);
    cfg.modules.common.functions = vec!["filesystem.file.read".into()];
    let mut registry = ToolRegistry::default();
    mcp_common::register(&mut registry).unwrap();
    (tmp, cfg, registry)
}

#[tokio::test]
async fn read_contract_and_recoverable_errors_over_stdio() {
    let (_dir, cfg, reg) = fixture();
    let log = Arc::new(TestLog::default());
    let router = Router::new(&cfg, &reg, log.clone()).unwrap();
    let mut client = Client::connect(router, log.clone()).await;
    let list = client.rpc("tools/list", json!({})).await;
    assert_eq!(list["result"]["tools"][0]["name"], READ);
    let created = client.call("task_create", json!({})).await;
    let id = &created["result"]["structuredContent"]["task_id"];
    for (path, code) in [
        ("../secret", "PATH_DENIED"),
        ("large", "READ_LIMIT_EXCEEDED"),
        ("binary", "INVALID_UTF8"),
    ] {
        let result = client.call(READ, json!({"task_id":id,"path":path})).await;
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], code, "{result}");
        assert_eq!(error["retryable"], false);
        assert!(error["request_id"].is_string());
    }
    let result = client
        .call(READ, json!({"task_id":id,"path":"bom.txt"}))
        .await;
    assert_eq!(
        result["result"],
        json!({"content":[{"type":"text","text":"R1,10k"}],"structuredContent":{"text":"R1,10k","bytes":6},"isError":false})
    );
    let records = log.0.lock().unwrap();
    let rendered = format!("{records:?}");
    for secret in ["R1,10k", "bom.txt", "../secret"] {
        assert!(!rendered.contains(secret))
    }
    for stream in [Stream::Tool, Stream::Audit, Stream::Error, Stream::System] {
        assert!(records.iter().any(|(s, _)| *s == stream));
    }
}

#[test]
fn multiple_roots_require_explicit_index_and_unknown_tools_fail_startup() {
    let (dir, mut cfg, reg) = fixture();
    let log = Arc::new(TestLog::default());
    cfg.modules
        .common
        .functions
        .push("filesystem.file.delete".into());
    assert!(matches!(
        Router::new(&cfg, &reg, log.clone()),
        Err(ToolError::UnknownTool)
    ));
    cfg.modules.common.functions.pop();
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("bom.txt"), "second").unwrap();
    cfg.modules.common.read_roots.push(other);
    let router = Router::new(&cfg, &reg, log).unwrap();
    let owner = Uuid::new_v4();
    let mcp_router::Output::Task(t) = router
        .call(owner, "task_create", &json!({}))
        .result
        .unwrap()
    else {
        panic!()
    };
    let mut args = json!({"task_id":t.task_id,"path":"bom.txt"});
    assert_eq!(
        router.call(owner, READ, &args).result.unwrap_err(),
        ToolError::InvalidArguments
    );
    args["root_index"] = json!(1);
    assert!(
        matches!(router.call(owner,READ,&args).result,Ok(mcp_router::Output::Application(mcp_registry::ToolOutput::Text(t))) if t=="second")
    );
}

const CAPTURE: &str = "common__desktop__screen__capture";

#[test]
fn file_only_and_disabled_settings_never_probe() {
    for (requested, backend) in [
        (false, mcp_config::Backend::Auto),
        (true, mcp_config::Backend::None),
    ] {
        let (_temp, mut cfg, _) = fixture();
        cfg.platform.desktop.backend = backend;
        if requested {
            cfg.modules
                .common
                .functions
                .push("desktop.screen.capture".into());
        }
        let mut registry = ToolRegistry::default();
        mcp_common::register_with_platform(
            &mut registry,
            mcp_platform::PlatformHandle::with_factory(|| panic!("unexpected desktop probe")),
        )
        .unwrap();
        let router = Router::new(&cfg, &registry, Arc::new(TestLog::default())).unwrap();
        assert_eq!(router.tools().len(), 1);
        assert_eq!(
            router
                .call(Uuid::new_v4(), CAPTURE, &json!({}))
                .result
                .unwrap_err(),
            ToolError::UnknownTool
        );
    }
}

#[test]
fn unsupported_backend_skips_only_capture_and_records_reason() {
    let (_temp, mut cfg, _) = fixture();
    cfg.modules
        .common
        .functions
        .push("desktop.screen.capture".into());
    #[cfg(windows)]
    let backend = mcp_config::Backend::X11;
    #[cfg(not(windows))]
    let backend = mcp_config::Backend::Auto;
    cfg.platform.desktop.backend = backend;
    let mut registry = ToolRegistry::default();
    mcp_common::register_with_platform(&mut registry, platform(backend)).unwrap();
    let log = Arc::new(TestLog::default());
    let router = Router::new(&cfg, &registry, log.clone()).unwrap();
    assert_eq!(router.tools().len(), 1);
    assert_eq!(router.tools()[0].spec().name(), READ);
    assert!(
        log.0
            .lock()
            .unwrap()
            .iter()
            .any(|(_, r)| r.error_code == Some("PLATFORM_UNSUPPORTED"))
    );
}

#[tokio::test]
async fn repeated_capture_shares_one_backend_and_task_lock() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use mcp_platform::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    struct Fake;
    impl DesktopBackend for Fake {
        fn supports(&self, _: DesktopCapability) -> bool {
            true
        }
        fn capture_screen(&self) -> Result<Screenshot, PlatformError> {
            Ok(Screenshot {
                png: STANDARD.decode(IMAGE).unwrap(),
                width: 1,
                height: 1,
            })
        }
    }
    let initialized = Arc::new(AtomicUsize::new(0));
    let count = initialized.clone();
    let handle = PlatformHandle::with_factory(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Fake))
    });
    let mut cfg = config();
    cfg.platform.desktop.backend = mcp_config::Backend::Auto;
    cfg.modules.common.functions = vec!["desktop.screen.capture".into()];
    let mut registry = ToolRegistry::default();
    mcp_common::register_with_platform(&mut registry, handle).unwrap();
    assert_eq!(initialized.load(Ordering::SeqCst), 0);
    let log = Arc::new(TestLog::default());
    let router = Router::new(&cfg, &registry, log.clone()).unwrap();
    let mut client = Client::connect(router, log.clone()).await;
    let created = client.call("task_create", json!({})).await;
    let args = json!({"task_id":created["result"]["structuredContent"]["task_id"]});
    for _ in 0..2 {
        let reply = client.call(CAPTURE, args.clone()).await;
        assert_eq!(
            reply["result"]["content"][0],
            json!({"type":"image","mimeType":"image/png","data":IMAGE})
        );
    }
    assert_eq!(initialized.load(Ordering::SeqCst), 1);
    client.call("task_finish", args).await;
    let records = log.0.lock().unwrap();
    let resources: Vec<_> = records
        .iter()
        .filter_map(|(_, r)| r.metrics.map(|m| m.resources))
        .collect();
    assert_eq!(resources, [0, 1, 1, 1, 1, 0]);
    assert!(!format!("{records:?}").contains(IMAGE));
}

mod automation;
mod build;

mod concurrency;
mod stress;
