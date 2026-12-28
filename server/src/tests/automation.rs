use super::*;
use mcp_platform::{
    DesktopBackend, DesktopCapability, Display, PlatformError, PlatformHandle, Scene, Screenshot,
    Window,
    input::{Point, Rect},
};

const WIN: &str = "common__desktop__window__list";
const CROP: &str = "common__desktop__window__capture";
struct Fake;
const RECT: Rect = Rect {
    x: -40,
    y: 0,
    width: 100,
    height: 90,
};
impl DesktopBackend for Fake {
    fn supports(&self, _: DesktopCapability) -> bool {
        true
    }
    fn ui_tree(
        &self,
        _: &Window,
        _: usize,
        _: usize,
        _: &dyn Fn() -> bool,
    ) -> Result<mcp_platform::ui::Tree, PlatformError> {
        let edit = mcp_platform::ui::Element {
            path: vec![],
            runtime: vec![1234],
            role: "edit".into(),
            name: "Label".into(),
            automation_id: "alias".into(),
            enabled: true,
            focused: true,
            protected: false,
            offscreen: false,
            actions: vec!["set_text"],
            selected: None,
            toggle: None,
            expanded: None,
            value: None,
            bounds: Some(RECT),
        };
        let password = mcp_platform::ui::Element {
            protected: true,
            name: "secret".into(),
            path: vec![0],
            ..edit.clone()
        };
        Ok(mcp_platform::ui::Tree {
            nodes: vec![edit, password],
            truncated: false,
        })
    }
    fn ui_call(
        &self,
        _: &Window,
        e: &mcp_platform::ui::Element,
        req: mcp_platform::ui::Request<'_>,
        _: &dyn Fn() -> bool,
    ) -> Result<String, PlatformError> {
        assert!(!e.protected);
        match req {
            mcp_platform::ui::Request::Text => Ok("label text".into()),
            mcp_platform::ui::Request::Action {
                kind: "set_text",
                text: Some("ok"),
                ..
            } => Ok(String::new()),
            _ => panic!("unexpected action"),
        }
    }
    fn focus(&self, w: &Window) -> Result<(), PlatformError> {
        assert_eq!(w.native, 555);
        Ok(())
    }
    fn act(
        &self,
        w: &Window,
        a: &mcp_platform::input::Action,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<usize, PlatformError> {
        assert_eq!(w.native, 555);
        mcp_platform::input::dispatch(a, cancelled, |_| Ok(()), |events| Ok(events.len()))
    }
    fn capture_screen(&self) -> Result<Screenshot, PlatformError> {
        unreachable!()
    }
    fn scene(&self) -> Result<Scene, PlatformError> {
        let window = Window {
            native: 555,
            kind: "window",
            pid: 99,
            created: 1,
            executable: "editor".into(),
            bounds: RECT,
            title: "Text".into(),
            focused: true,
            dpi: 120,
        };
        Ok(Scene {
            desktop: RECT,
            cursor: Point { x: 1, y: 1 },
            displays: vec![Display {
                bounds: RECT,
                primary: true,
                dpi: 120,
            }],
            windows: vec![
                Window {
                    executable: "excluded".into(),
                    ..window.clone()
                },
                window,
            ],
        })
    }
    fn capture_rect(&self, rect: Rect) -> Result<Screenshot, PlatformError> {
        Ok(Screenshot {
            width: rect.width as u32,
            height: rect.height as u32,
            png: vec![1, 2],
        })
    }
}
async fn start(extra: &[&str]) -> Client {
    let mut cfg = config();
    cfg.platform.desktop.backend = mcp_config::Backend::Auto;
    let c = &mut cfg.modules.common;
    c.functions = [
        "desktop.window.list",
        "desktop.window.capture",
        "desktop.screen.observe",
        "desktop.screen.display",
        "desktop.screen.region",
    ]
    .into_iter()
    .chain(extra.iter().copied())
    .map(str::to_string)
    .collect();
    c.desktop_programs = vec!["editor".into()];
    c.isolated_desktop = true;
    let mut r = ToolRegistry::default();
    mcp_common::register_with_platform(&mut r, PlatformHandle::with_factory(|| Ok(Box::new(Fake))))
        .unwrap();
    let log = Arc::new(TestLog::default());
    Client::connect(Router::new(&cfg, &r, log.clone()).unwrap(), log).await
}
#[tokio::test]
async fn observations_restrict_windows_regions_and_task_ownership() {
    let mut c = start(&[]).await;
    let a =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let resp = c.call(WIN, json!({"task_id":a})).await;
    let windows = resp["result"]["structuredContent"]["windows"]
        .as_array()
        .unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["kind"], "window");
    assert!(!resp.to_string().contains("editor"));
    let w = &windows[0]["window_id"];
    let reply = c.call(CROP, json!({"task_id":a,"window_id":w})).await;
    assert_eq!(reply["result"]["structuredContent"]["width"], 100);
    assert_eq!(reply["result"]["structuredContent"]["bounds"]["x"], -40);
    assert_eq!(reply["result"]["structuredContent"]["window_id"], *w);
    let bad = c
        .call(CROP, json!({"task_id":a,"window_id":w,"format":"bmp"}))
        .await;
    assert_eq!(bad["error"]["code"], -32602);
    let scr = c
        .call("common__desktop__screen__observe", json!({"task_id":a}))
        .await;
    let display = &scr["result"]["structuredContent"]["displays"][0]["display_id"];
    let d = c
        .call(
            "common__desktop__screen__display",
            json!({"task_id":a,"display_id":display}),
        )
        .await;
    assert_eq!(d["result"]["content"][0]["mimeType"], "image/png");
    let invalid = c
        .call(
            "common__desktop__screen__region",
            json!({"task_id":a,"x":-41,"y":0,"width":10,"height":10}),
        )
        .await;
    assert_eq!(invalid["error"]["code"], -32602);
    c.call("task_finish", json!({"task_id":a})).await;
    let b =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let denied = c.call(CROP, json!({"task_id":b,"window_id":w})).await;
    assert_eq!(
        denied["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
}

#[tokio::test]
async fn authorized_batch_replays_response_without_repeating_input() {
    const BATCH: &str = "common__desktop__actions__execute";
    let mut c = start(&[
        "desktop.actions.execute",
        "desktop.mouse.click",
        "desktop.keyboard.press",
    ])
    .await;
    let task =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let w = c.call(WIN, json!({"task_id":task})).await["result"]["structuredContent"]["windows"][0]
        ["window_id"]
        .clone();
    let img = c.call(CROP, json!({"task_id":task,"window_id":w})).await;
    let capture = &img["result"]["structuredContent"]["capture_id"];
    let mut request = json!({"task_id":task,"window_id":w,"space":"capture_px","capture_id":capture,"capture_after":true,"idempotency_key":uuid::Uuid::new_v4(),
       "actions":[{"action":"click","x":99,"y":2},{"action":"press","key":"enter"}]});
    for invalid in [
        json!({"action":"press","key":"invalid"}),
        json!({"action":"click","x":100,"y":0}),
        json!({"action":"press","key":"a","window_id":w}),
        json!({"action":"type","text":"denied"}),
    ] {
        let mut bad = request.clone();
        bad.as_object_mut().unwrap().remove("idempotency_key");
        bad["actions"][1] = invalid;
        let reply = c.call(BATCH, bad).await;
        assert!(
            reply["error"]["code"] == -32602 || reply["result"]["isError"] == true,
            "{reply}"
        );
    }
    let ok = c.call(BATCH, request.clone()).await;
    let result = &ok["result"]["structuredContent"];
    assert_eq!(result["accepted_events"], json!([3, 2]), "{ok}");
    assert_eq!(ok["result"]["content"][0]["mimeType"], "image/png");
    assert_ne!(result["window_id"], w);
    assert_ne!(&result["capture_id"], capture);
    let replay = c.call(BATCH, request.clone()).await;
    assert_eq!(&replay["result"]["structuredContent"], result);
    request["actions"][0]["x"] = json!(0);
    assert_eq!(
        c.call(BATCH, request.clone()).await["error"]["code"],
        -32602
    );
    request.as_object_mut().unwrap().remove("idempotency_key");
    assert_eq!(
        c.call(BATCH, request.clone()).await["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
    request["window_id"] = result["window_id"].clone();
    assert_eq!(
        c.call(BATCH, request.clone()).await["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
    request["capture_id"] = result["capture_id"].clone();
    assert_eq!(
        c.call(BATCH, request).await["result"]["structuredContent"]["completed"],
        2
    );
}

#[tokio::test]
async fn input_requires_fresh_refs_and_cannot_be_replayed() {
    let mut c = start(&[
        "desktop.window.focus",
        "desktop.mouse.move",
        "desktop.mouse.click",
        "desktop.mouse.drag",
        "desktop.mouse.scroll",
        "desktop.keyboard.type",
        "desktop.keyboard.press",
        "desktop.keyboard.hotkey",
    ])
    .await;
    let task =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    for (method, mut args, count) in [
        ("window__focus", json!({}), 0),
        ("mouse__move", json!({"x":-5,"y":20}), 1),
        (
            "mouse__click",
            json!({"x":0,"y":2,"count":2,"button":"right"}),
            5,
        ),
        (
            "mouse__drag",
            json!({"x":0,"y":2,"end_x":15,"end_y":6,"steps":3}),
            6,
        ),
        ("mouse__scroll", json!({"x":0,"y":2,"amount":-1}), 2),
        ("keyboard__type", json!({"text":"試😀"}), 6),
        ("keyboard__press", json!({"key":"enter"}), 2),
        ("keyboard__hotkey", json!({"keys":["ctrl","a"]}), 4),
    ] {
        let list = c.call(WIN, json!({"task_id":task})).await;
        args["task_id"] = task.clone();
        args["window_id"] = list["result"]["structuredContent"]["windows"][0]["window_id"].clone();
        let name = format!("common__desktop__{method}");
        let out = c.call(&name, args.clone()).await;
        let content = &out["result"]["structuredContent"];
        if count == 0 {
            assert_eq!(content["focused"], true)
        } else {
            assert_eq!(content["accepted_events"], count, "{out}")
        }
        let replay = c.call(&name, args).await;
        assert_eq!(
            replay["result"]["structuredContent"]["code"],
            "TARGET_CHANGED"
        );
    }
    let bad = c
        .call(
            "common__desktop__mouse__click",
            json!({"task_id":task,"window_id":"raw","x":0,"y":0,"count":9}),
        )
        .await;
    assert_eq!(bad["error"]["code"], -32602);
}

#[test]
fn input_requires_configured_isolation_and_programs() {
    let mut cfg = config();
    cfg.modules.common.functions = vec!["desktop.mouse.click".into()];
    let mut r = ToolRegistry::default();
    mcp_common::register_with_platform(
        &mut r,
        PlatformHandle::with_factory(|| panic!("not authorized")),
    )
    .unwrap();
    cfg.platform.desktop.backend = mcp_config::Backend::None;
    let hidden = Router::new(&cfg, &r, Arc::new(TestLog::default())).unwrap();
    drop(hidden);
    cfg.platform.desktop.backend = mcp_config::Backend::Auto;
    for isolated in [false, true] {
        cfg.modules.common.isolated_desktop = isolated;
        assert!(Router::new(&cfg, &r, Arc::new(TestLog::default())).is_err());
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn command_profiles_are_exact_and_headless() {
    let (_temp, mut cfg, registry) = fixture();
    cfg.modules.common.functions = vec!["system.command.run".into()];
    cfg.modules.common.commands.insert(
        "version".into(),
        mcp_config::CommandProfile {
            executable: "/usr/bin/dash".into(),
            working_directory: "/usr/bin".into(),
            args: vec!["-c".into(), "printf example-value".into()],
            timeout_secs: 3,
        },
    );
    let log = Arc::new(TestLog::default());
    let mut c = Client::connect(
        Router::new(&cfg, &registry, log.clone()).unwrap(),
        log.clone(),
    )
    .await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let tool = "common__system__command__run";
    let list = c.rpc("tools/list", json!({})).await;
    let spec = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == tool)
        .unwrap();
    assert_eq!(
        spec["inputSchema"]["properties"]["profile"]["enum"],
        json!(["version"])
    );
    assert!(!list.to_string().contains("example-value"));
    assert!(!list.to_string().contains("/usr/bin"));
    let denied = c
        .call(tool, json!({"task_id":id,"profile":"unknown"}))
        .await;
    assert_eq!(denied["result"]["structuredContent"]["code"], "PATH_DENIED");
    let extra = c
        .call(
            tool,
            json!({"task_id":id,"profile":"version","args":["other"]}),
        )
        .await;
    assert_eq!(extra["error"]["code"], -32602);
    let ok = c
        .call(tool, json!({"task_id":id,"profile":"version"}))
        .await;
    assert_eq!(ok["result"]["structuredContent"]["stdout"], "example-value");
    assert!(!format!("{:?}", log.0.lock().unwrap()).contains("example-value"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn launches_only_approved_applications_and_tracks_exit() {
    let (_temp, mut cfg, registry) = fixture();
    let c = &mut cfg.modules.common;
    c.functions = vec![
        "system.application.launch".into(),
        "system.application.status".into(),
    ];
    c.isolated_desktop = true;
    c.applications.insert(
        "sample".into(),
        mcp_config::CommandProfile {
            executable: "/usr/bin/dash".into(),
            working_directory: "/usr/bin".into(),
            args: vec!["-c".into(), "sleep 0.5".into()],
            timeout_secs: 0,
        },
    );
    let log = Arc::new(TestLog::default());
    let mut c = Client::connect(Router::new(&cfg, &registry, log.clone()).unwrap(), log).await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let args = json!({"task_id":id,"profile":"sample"});
    let launch = "common__system__application__launch";
    let status = "common__system__application__status";
    assert_eq!(
        c.call(status, args.clone()).await["result"]["structuredContent"]["state"],
        "not_started"
    );
    for started in [true, false] {
        assert_eq!(
            c.call(launch, args.clone()).await["result"]["structuredContent"]["started"],
            started
        );
    }
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let reply = c.call(status, args.clone()).await;
        if reply["result"]["structuredContent"]["state"] == "exited" {
            assert_eq!(reply["result"]["structuredContent"]["exit_code"], 0);
            return;
        }
    }
    panic!("application did not exit")
}

#[tokio::test]
async fn workspace_inventory_rejects_unsafe_files_and_log_overlap() {
    let (tmp, mut cfg, reg) = fixture();
    cfg.modules.common.functions = vec![
        "filesystem.directory.list".into(),
        "filesystem.directory.search".into(),
        "filesystem.file.info".into(),
    ];
    cfg.modules.common.workspace_root = Some(cfg.logging.directory.clone());
    let log = Arc::new(TestLog::default());
    assert!(Router::new(&cfg, &reg, log.clone()).is_err());
    let dir = tmp.path().join("workspace");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("A.TXT"), "abc").unwrap();
    std::fs::write(dir.join("other"), "d").unwrap();
    std::fs::hard_link(dir.join("other"), dir.join("alias")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&cfg.logging.directory, dir.join("linked")).unwrap();
    cfg.modules.common.workspace_root = Some(dir.clone());
    cfg.modules.common.desktop_programs = vec![dir.join("program.exe")];
    assert!(Router::new(&cfg, &reg, log.clone()).is_err());
    cfg.modules.common.desktop_programs.clear();
    let mut c = Client::connect(Router::new(&cfg, &reg, log.clone()).unwrap(), log).await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let list = c
        .call("common__filesystem__directory__list", json!({"task_id":id}))
        .await;
    assert_eq!(
        list["result"]["structuredContent"]["files"],
        json!([{"name":"A.TXT","bytes":3}])
    );
    let search = c
        .call(
            "common__filesystem__directory__search",
            json!({"task_id":id,"query":"txT"}),
        )
        .await;
    assert_eq!(
        search["result"]["structuredContent"],
        list["result"]["structuredContent"]
    );
    let info = "common__filesystem__file__info";
    for name in ["alias", "../logs", "a:b", "AUX.txt", "linked", "other"] {
        let bad = c.call(info, json!({"task_id":id,"name":name})).await;
        assert_eq!(bad["result"]["structuredContent"]["code"], "PATH_DENIED");
    }
    let valid = c.call(info, json!({"task_id":id,"name":"A.TXT"})).await;
    assert_eq!(valid["result"]["structuredContent"]["bytes"], 3);
}

#[tokio::test]
async fn workspace_write_contract_preserves_existing_destinations() {
    let (tmp, mut cfg, reg) = fixture();
    let dir = tmp.path().join("work");
    std::fs::create_dir(&dir).unwrap();
    cfg.modules.common.workspace_root = Some(dir.clone());
    cfg.modules.common.functions = ["create", "edit", "copy", "move"]
        .map(|v| format!("filesystem.file.{v}"))
        .into();
    let log = Arc::new(TestLog::default());
    let mut c = Client::connect(Router::new(&cfg, &reg, log.clone()).unwrap(), log.clone()).await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    for (name, mut args, ok) in [
        ("create", json!({"name":"a","text":"original value"}), true),
        ("create", json!({"name":"a","text":"conflict"}), false),
        ("copy", json!({"name":"a","destination":"b"}), true),
        ("edit", json!({"name":"a","text":"新"}), true),
        ("copy", json!({"name":"a","destination":"b"}), false),
        ("move", json!({"name":"a","destination":"b"}), false),
        ("move", json!({"name":"a","destination":"c"}), true),
        (
            "create",
            json!({"name":"../logs/file","text":"forbidden"}),
            false,
        ),
        (
            "move",
            json!({"name":"c","destination":"../logs/moved"}),
            false,
        ),
        ("edit", json!({"name":"missing","text":"no"}), false),
    ] {
        args["task_id"] = id.clone();
        let reply = c
            .call(&format!("common__filesystem__file__{name}"), args)
            .await;
        assert_eq!(reply["result"]["isError"], !ok, "{name} {reply}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("b")).unwrap(),
        "original value"
    );
    assert_eq!(std::fs::read_to_string(dir.join("c")).unwrap(), "新");
    assert!(!dir.join("a").exists());
    std::fs::hard_link(dir.join("c"), dir.join("link")).unwrap();
    let res = c
        .call(
            "common__filesystem__file__edit",
            json!({"task_id":id,"name":"link","text":"bad"}),
        )
        .await;
    assert_eq!(res["result"]["structuredContent"]["code"], "PATH_DENIED");
    assert_eq!(std::fs::read_to_string(dir.join("c")).unwrap(), "新");
    assert!(!format!("{:?}", log.0.lock().unwrap()).contains("original value"));
    assert_eq!(
        std::fs::read_dir(&cfg.logging.directory).unwrap().count(),
        0
    );
}

#[tokio::test]
async fn semantic_elements_are_private_filtered_and_one_use() {
    let mut c = start(&[
        "desktop.ui.snapshot",
        "desktop.ui.search",
        "desktop.ui.inspect",
        "desktop.ui.expand",
        "desktop.ui.read_text",
        "desktop.ui.action",
    ])
    .await;
    let task =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let window=c.call(WIN,json!({"task_id":task})).await["result"]["structuredContent"]["windows"][0]["window_id"].clone();
    let mut args = json!({"task_id":task,"window_id":window});
    let result = c.call("common__desktop__ui__snapshot", args.clone()).await;
    assert!(!result.to_string().contains("secret"));
    let nodes = &result["result"]["structuredContent"]["elements"];
    let search = c
        .call(
            "common__desktop__ui__search",
            json!({"task_id":task,"window_id":window,"query":"ALIAS"}),
        )
        .await;
    assert_eq!(
        search["result"]["structuredContent"]["elements"],
        json!([nodes[0]])
    );
    args["element_id"] = nodes[1]["element_id"].clone();
    assert_eq!(
        c.call("common__desktop__ui__read_text", args.clone()).await["result"]["structuredContent"]
            ["code"],
        "PATH_DENIED"
    );
    args["element_id"] = nodes[0]["element_id"].clone();
    assert_eq!(
        c.call("common__desktop__ui__expand", args.clone()).await["result"]["structuredContent"]["elements"]
            [0],
        nodes[1]
    );
    assert_eq!(
        c.call("common__desktop__ui__inspect", args.clone()).await["result"]["structuredContent"],
        nodes[0]
    );
    assert_eq!(
        c.call("common__desktop__ui__read_text", args.clone()).await["result"]["structuredContent"]
            ["text"],
        "label text"
    );
    args["action"] = json!("set_text");
    args["text"] = json!("ok");
    let action = "common__desktop__ui__action";
    assert_eq!(
        c.call(action, args.clone()).await["result"]["structuredContent"]["dispatched"],
        true
    );
    assert_eq!(
        c.call(action, args).await["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
}
