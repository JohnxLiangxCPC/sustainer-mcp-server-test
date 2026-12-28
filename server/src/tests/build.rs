use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use mcp_registry::Operation;

async fn start(cfg: &Config, r: &ToolRegistry) -> (Client, Value) {
    let log = Arc::new(TestLog::default());
    let mut c = Client::connect(Router::new(cfg, r, log.clone()).unwrap(), log).await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    (c, id)
}
async fn call(c: &mut Client, id: &Value, op: Operation, mut args: Value) -> Value {
    args["task_id"] = id.clone();
    let result = c.call(&op.id().replace('.', "__"), args).await;
    assert!(
        result["result"]["isError"] != true && result["error"].is_null(),
        "{result}"
    );
    result["result"]["structuredContent"].clone()
}
fn transfer_config(cfg: &mut Config, path: &std::path::Path) {
    let common = &mut cfg.modules.common;
    common.workspace_root = Some(path.to_owned());
    common.functions = Operation::ALL
        .iter()
        .filter(|op| op.transfer())
        .map(|op| op.id()[7..].into())
        .collect();
}
async fn put(c: &mut Client, id: &Value, path: &str, data: &[u8]) -> Value {
    use Operation::*;
    let u =
        call(c, id, UploadBegin, json!({"path":path,"size":data.len()})).await["upload_id"].clone();
    let mut at = 0;
    for chunk in data.chunks(65536) {
        let next = call(
            c,
            id,
            UploadChunk,
            json!({"upload_id":u,"offset":at,"data":STANDARD.encode(chunk)}),
        )
        .await;
        at += chunk.len();
        assert_eq!(next["next_offset"], at);
    }
    call(c, id, UploadFinish, json!({"upload_id":u})).await
}

#[test]
fn claims_follow_directory_identities_and_process_lifetimes() {
    use mcp_registry::{Hold, Mode, Request, Resource, ValidatedArgs};
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    let nested = root.join("project");
    let outside = tmp.path().join("other");
    for dir in [&nested, &outside] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("file"), "ok").unwrap();
    }
    transfer_config(&mut cfg, &root);
    cfg.modules
        .common
        .functions
        .push("filesystem.file.read".into());
    cfg.modules.common.read_roots = vec![root, nested, outside];
    let policy = mcp_permission::Policy::build(&cfg, &r).unwrap();
    let read = |n, path: &str| {
        policy
            .authorize(Request::File {
                root_index: Some(n),
                path: path.into(),
            })
            .unwrap()
            .claims()
    };
    let shared = read(0, "project/file");
    assert_eq!(shared, read(1, "file"));
    assert_eq!(shared.len(), 2);
    assert_eq!(read(2, "file").len(), 1);
    let upload = policy
        .authorize(Request::Operation(Operation::UploadFinish, json!({})))
        .unwrap();
    assert!(shared.iter().any(|claim| claim.conflicts(upload.claim())));
    assert!(shared.iter().all(|c| c.mode == Mode::SharedRead));
    let ValidatedArgs::Workspace { root, .. } = upload else {
        unreachable!()
    };
    let claims = ValidatedArgs::Terminal {
        op: Operation::SessionCreate,
        args: json!({}),
        root,
        shell: None,
        path: vec![],
    }
    .claims();
    for key in [Resource::Process, Resource::Workspace] {
        assert!(
            claims
                .iter()
                .any(|c| c.key == key && c.hold == Hold::Task && c.mode == Mode::Exclusive)
        );
    }
}

#[tokio::test]
async fn binary_chunks_nested_paths_and_integrity() {
    use Operation::*;
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    transfer_config(&mut cfg, &root);
    let (mut c, id) = start(&cfg, &r).await;
    let path = "project/src/test.bin";
    let raw = [0, 255, 13, 10, 128].repeat(40000);
    let up = put(&mut c, &id, path, &raw).await;
    assert_eq!(std::fs::read(root.join(path)).unwrap(), raw);
    let info = call(&mut c, &id, Digest, json!({"path":path})).await;
    assert_eq!(info["sha256"], up["sha256"]);
    let mut bytes = vec![];
    loop {
        let data = call(
            &mut c,
            &id,
            Download,
            json!({"path":path,"offset":bytes.len()}),
        )
        .await;
        bytes.extend(STANDARD.decode(data["data"].as_str().unwrap()).unwrap());
        if data["eof"] == true {
            break;
        }
    }
    assert_eq!(bytes, raw);
    let bad = c
        .call(
            "common__transfer__upload__begin",
            json!({"task_id":id,"path":"a/../../bad","size":0}),
        )
        .await;
    assert_eq!(bad["result"]["structuredContent"]["code"], "PATH_DENIED");
    let u = call(
        &mut c,
        &id,
        UploadBegin,
        json!({"path":"corrupt","size":1,"sha256":"0".repeat(64)}),
    )
    .await["upload_id"]
        .clone();
    let chunk = json!({"task_id":id,"upload_id":u,"offset":0,"data":"QQ=="});
    call(&mut c, &id, UploadChunk, chunk.clone()).await;
    assert_eq!(
        c.call("common__transfer__upload__chunk", chunk).await["error"]["code"],
        -32602
    );
    assert_eq!(
        c.call(
            "common__transfer__upload__finish",
            json!({"task_id":id,"upload_id":u})
        )
        .await["error"]["code"],
        -32602
    );
    assert!(!root.join("corrupt").exists());
    call(&mut c, &id, UploadAbort, json!({"upload_id":u})).await;
    let u =
        call(&mut c, &id, UploadBegin, json!({"path":path,"size":0})).await["upload_id"].clone();
    assert_eq!(
        c.call(
            "common__transfer__upload__finish",
            json!({"task_id":id,"upload_id":u})
        )
        .await["result"]["structuredContent"]["code"],
        "PATH_DENIED"
    );
    assert_eq!(std::fs::read(root.join(path)).unwrap(), raw);
    c.call("task_finish", json!({"task_id":id})).await;
    let second =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    assert_eq!(
        c.call(
            "common__transfer__upload__abort",
            json!({"task_id":second,"upload_id":u})
        )
        .await["result"]["structuredContent"]["code"],
        "PATH_DENIED"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&cfg.logging.directory, root.join("link")).unwrap();
        let bad = c
            .call(
                "common__transfer__download__chunk",
                json!({"task_id":second,"path":"link/test","offset":0}),
            )
            .await;
        assert_eq!(bad["result"]["structuredContent"]["code"], "PATH_DENIED");
    }
}

#[cfg(target_os = "linux")]
fn shells(cfg: &mut Config, root: &std::path::Path) {
    transfer_config(cfg, root);
    let c = &mut cfg.modules.common;
    c.functions.extend(
        Operation::ALL
            .iter()
            .filter(|o| o.terminal())
            .map(|op| op.id()[7..].to_owned()),
    );
    c.isolated_terminal = true;
    c.terminal_shells
        .insert("sh".into(), "/usr/bin/dash".into());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn upload_build_execute_and_download() {
    use Operation::*;
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    shells(&mut cfg, &root);
    let toolchain = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(toolchain.status.success());
    cfg.modules.common.terminal_path.push(
        std::path::Path::new(std::str::from_utf8(&toolchain.stdout).unwrap().trim()).join("bin"),
    );
    let (mut c, id) = start(&cfg, &r).await;
    put(
        &mut c,
        &id,
        "project/src/main.rs",
        br#"fn main(){std::fs::write("artifact.bin",[0,1,2,255]).unwrap();}
#[test] fn check(){assert_eq!(2+2,4);}"#,
    )
    .await;
    put(
        &mut c,
        &id,
        "project/Cargo.toml",
        br#"[package]
name = "mcp_fixture"
version = "0.1.0"
edition = "2024"
"#,
    )
    .await;
    let sid = call(&mut c, &id, SessionCreate, json!({"shell":"sh"})).await["session_id"].clone();
    assert_eq!(
        call(&mut c, &id, SessionList, json!({})).await["sessions"][0]["session_id"],
        sid
    );
    let dir = call(
        &mut c,
        &id,
        SetDir,
        json!({"session_id":sid,"path":"project"}),
    )
    .await;
    assert_eq!(dir["path"], root.join("project").to_str().unwrap());
    assert_eq!(
        call(&mut c, &id, GetDir, json!({"session_id":sid})).await,
        dir
    );
    let a = call(
        &mut c,
        &id,
        Execute,
        json!({"session_id":sid,"command":"export TEST_LABEL='persisted'; printf err >&2; false"}),
    )
    .await;
    assert_eq!(a["exit_code"], 1);
    assert_eq!(a["stderr"], "err");
    let run=call(&mut c,&id,Async,json!({"session_id":sid,"command":"printf '%s' \"$TEST_LABEL\"; rustc src/main.rs -o demo && ./demo && cargo build --offline --quiet && cp target/debug/mcp_fixture dist.bin"})).await;
    let op = json!({"session_id":sid,"operation_id":run["operation_id"]});
    let mut wait = op.clone();
    wait["wait_ms"] = json!(2000);
    for _ in 0..5 {
        if call(&mut c, &id, JobStatus, wait.clone()).await["state"] != "running" {
            break;
        }
    }
    let out = call(&mut c, &id, Output, op).await;
    assert_eq!(out["exit_code"], 0, "{out}");
    assert_eq!(out["stdout"], "persisted");
    let suite = call(
        &mut c,
        &id,
        Execute,
        json!({"session_id":sid,"command":"cargo test --offline","test_format":"cargo"}),
    )
    .await;
    assert_eq!(suite["test_report"]["status"], "passed", "{suite}");
    assert_eq!(suite["test_report"]["ran"], 1);
    let data = call(
        &mut c,
        &id,
        Download,
        json!({"path":"project/artifact.bin","offset":0}),
    )
    .await;
    assert_eq!(data["data"], "AAEC/w==");
    // Cargo may hard-link its binary to target/debug/deps. Publish a new
    // single-link file for the transfer policy, without loosening path checks.
    let executable = call(&mut c, &id, Digest, json!({"path":"project/dist.bin"})).await;
    assert!(executable["size"].as_u64().unwrap() > 0);
    let prefix = call(
        &mut c,
        &id,
        Download,
        json!({"path":"project/dist.bin","offset":0,"length":4}),
    )
    .await;
    assert_eq!(
        STANDARD.decode(prefix["data"].as_str().unwrap()).unwrap(),
        b"\x7fELF"
    );
    let noisy = call(
        &mut c,
        &id,
        Execute,
        json!({"session_id":sid,"command":"printf '%070000d' 0; printf '%070000d' 1 >&2"}),
    )
    .await;
    assert_eq!(noisy["truncated"], true);
    assert_eq!(noisy["stdout"].as_str().unwrap().len(), 65536);
    assert_eq!(noisy["stderr"].as_str().unwrap().len(), 65536);
    let clean = call(
        &mut c,
        &id,
        Execute,
        json!({"session_id":sid,"command":"printf next"}),
    )
    .await;
    assert_eq!(clean["stdout"], "next");
    assert_eq!(clean["stderr"], "");
    let stale = c
        .call(
            "common__terminal__command__output",
            json!({"task_id":id,"session_id":sid,"operation_id":noisy["operation_id"]}),
        )
        .await;
    assert_eq!(stale["result"]["structuredContent"]["code"], "PATH_DENIED");
    call(&mut c, &id, SessionClose, json!({"session_id":sid})).await;
    assert_eq!(
        call(&mut c, &id, SessionList, json!({})).await["sessions"],
        json!([])
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sessions_require_opt_in_and_stop_on_cancel_timeout_and_finish() {
    use Operation::*;
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    shells(&mut cfg, &root);
    cfg.modules.common.isolated_terminal = false;
    assert!(Router::new(&cfg, &r, Arc::new(TestLog::default())).is_err());
    cfg.modules.common.isolated_terminal = true;
    let (mut c, id) = start(&cfg, &r).await;
    let session =
        call(&mut c, &id, SessionCreate, json!({"shell":"sh"})).await["session_id"].clone();
    let run = call(
        &mut c,
        &id,
        Async,
        json!({"session_id":session,"command":"printf live; sleep 30"}),
    )
    .await;
    let op = json!({"session_id":session,"operation_id":run["operation_id"]});
    let mut wait = op.clone();
    wait["wait_ms"] = json!(10001);
    wait["task_id"] = id.clone();
    assert_eq!(
        c.call("common__terminal__command__output", wait.clone())
            .await["error"]["code"],
        -32602
    );
    wait["wait_ms"] = json!(50);
    let before = std::time::Instant::now();
    assert_eq!(call(&mut c, &id, Output, wait).await["state"], "running");
    assert!(before.elapsed() >= Duration::from_millis(45));
    for _ in 0..50 {
        if call(&mut c, &id, Output, op.clone()).await["stdout"] == "live" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        call(&mut c, &id, Output, op.clone()).await["stdout"],
        "live"
    );
    assert_eq!(call(&mut c, &id, Cancel, op).await["state"], "cancelled");
    let session =
        call(&mut c, &id, SessionCreate, json!({"shell":"sh"})).await["session_id"].clone();
    assert_eq!(
        call(
            &mut c,
            &id,
            Execute,
            json!({"session_id":session,"command":"sleep 30","timeout_secs":1})
        )
        .await["state"],
        "timed_out"
    );
    let session =
        call(&mut c, &id, SessionCreate, json!({"shell":"sh"})).await["session_id"].clone();
    let raw = call(
        &mut c,
        &id,
        Execute,
        json!({"session_id":session,"command":"printf %s $$"}),
    )
    .await;
    let pid = raw["stdout"].as_str().unwrap().parse::<u32>().unwrap();
    call(
        &mut c,
        &id,
        Async,
        json!({"session_id":session,"command":"sleep 30"}),
    )
    .await;
    assert_eq!(
        c.call("task_finish", json!({"task_id":id})).await["result"]["structuredContent"]["state"],
        "completed"
    );
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    let later =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    assert_eq!(
        call(&mut c, &later, SessionList, json!({})).await["sessions"],
        json!([])
    );
    let reuse = c
        .call(
            "common__terminal__command__execute",
            json!({"task_id":later,"session_id":session,"command":"printf stale"}),
        )
        .await;
    assert_eq!(reuse["result"]["structuredContent"]["code"], "PATH_DENIED");
}

#[tokio::test]
async fn project_tree_filters_unsafe_entries_and_bounds_subtrees() {
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("tree");
    let project = root.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/main.rs"), "hello").unwrap();
    std::fs::write(project.join("manifest"), "abc").unwrap();
    std::fs::write(project.join(".hidden"), "secret").unwrap();
    std::fs::write(project.join("alias"), "no").unwrap();
    std::fs::hard_link(project.join("alias"), project.join("duplicate")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&cfg.logging.directory, project.join("linked")).unwrap();
    cfg.modules.common.workspace_root = Some(root);
    cfg.modules.common.functions = vec!["filesystem.directory.tree".into()];
    let (mut c, id) = start(&cfg, &r).await;
    let result = call(&mut c, &id, Operation::Tree, json!({"path":"project"})).await;
    assert_eq!(
        result,
        json!({"entries":[{"path":"project/manifest","type":"file","bytes":3},{"path":"project/src","type":"directory"},{"path":"project/src/main.rs","type":"file","bytes":5}],"truncated":false})
    );
    let root = call(&mut c, &id, Operation::Tree, json!({"depth":1})).await;
    assert_eq!(root["entries"].as_array().unwrap().len(), 1);
    let short = call(&mut c, &id, Operation::Tree, json!({"limit":2})).await;
    assert_eq!(short["truncated"], true);
    for path in [
        "../logs",
        "project//src",
        "project/linked",
        "project/manifest",
    ] {
        let res = c
            .call(
                "common__filesystem__directory__tree",
                json!({"task_id":id,"path":path}),
            )
            .await;
        assert_eq!(res["result"]["structuredContent"]["code"], "PATH_DENIED");
    }
}

#[tokio::test]
async fn project_line_pages_pin_revision_and_preserve_endings() {
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    std::fs::create_dir(root.join("src")).unwrap();
    let file = root.join("src/code");
    std::fs::write(&file, "第一行\r\n\nlast").unwrap();
    cfg.modules.common.workspace_root = Some(root);
    cfg.modules.common.functions = vec!["filesystem.file.read_lines".into()];
    let (mut c, id) = start(&cfg, &r).await;
    let first = call(
        &mut c,
        &id,
        Operation::ReadLines,
        json!({"path":"src/code","limit":2}),
    )
    .await;
    assert_eq!(first["text"], "第一行\r\n\n");
    assert_eq!(first["next_line"], 3);
    let args = json!({"task_id":id,"path":"src/code","start_line":first["next_line"],"expected_sha256":first["sha256"]});
    let last = call(&mut c, &id, Operation::ReadLines, args.clone()).await;
    assert_eq!(last["text"], "last");
    assert!(last["next_line"].is_null());
    let tool = "common__filesystem__file__read_lines";
    std::fs::write(&file, "changed").unwrap();
    assert_eq!(
        c.call(tool, args).await["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
    let args = json!({"task_id":id,"path":"src/code"});
    for (data, code) in [
        (vec![0xff], "INVALID_UTF8"),
        (vec![0], "INVALID_UTF8"),
        (vec![b'a'; 65537], "READ_LIMIT_EXCEEDED"),
        (vec![b'\n'; 1048577], "READ_LIMIT_EXCEEDED"),
    ] {
        std::fs::write(&file, data).unwrap();
        assert_eq!(
            c.call(tool, args.clone()).await["result"]["structuredContent"]["code"],
            code
        );
    }
    std::fs::write(&file, "").unwrap();
    let empty = call(&mut c, &id, Operation::ReadLines, args).await;
    assert_eq!(empty["line_count"], 0);
    assert_eq!(
        empty["sha256"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[tokio::test]
async fn project_text_search_is_literal_bounded_and_redacted() {
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/private.rs"),
        format!("skip\n一😀.secret*\r\n{}.secret*", "行".repeat(400)),
    )
    .unwrap();
    std::fs::write(root.join("notes"), "xsecretX\n.secret*").unwrap();
    cfg.modules.common.workspace_root = Some(root);
    cfg.modules.common.functions = vec!["filesystem.text.search".into()];
    let log = Arc::new(TestLog::default());
    let mut c = Client::connect(Router::new(&cfg, &r, log.clone()).unwrap(), log.clone()).await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let mut args = json!({"paths":["src/private.rs","notes"],"query":".secret*"});
    let result = call(&mut c, &id, Operation::TextSearch, args.clone()).await;
    let hits = &result["files"][0]["matches"];
    assert_eq!(hits[0]["line"], 2);
    assert_eq!(hits[0]["column"], 3);
    assert_eq!(hits[1]["column"], 401);
    assert!(hits[1]["snippet"].as_str().unwrap().ends_with(".secret*"));
    assert_eq!(result["files"][1]["matches"][0]["line"], 2);
    assert_eq!(result["truncated"], false);
    args["limit"] = json!(1);
    let short = call(&mut c, &id, Operation::TextSearch, args.clone()).await;
    assert_eq!(short["truncated"], true);
    assert_eq!(short["files"].as_array().unwrap().len(), 1);
    args["task_id"] = id;
    for paths in [
        json!([]),
        json!(["notes", "notes"]),
        json!(["notes", "../logs"]),
        json!(["notes", "binary"]),
    ] {
        args["paths"] = paths;
        let resp = c
            .call("common__filesystem__text__search", args.clone())
            .await;
        assert!(
            resp["result"]["isError"] == true || resp["error"].is_object(),
            "{resp}"
        );
        assert!(!resp.to_string().contains("一😀"));
    }
    let records = format!("{:?}", log.0.lock().unwrap());
    assert!(!records.contains("secret") && !records.contains("private.rs"));
}

#[tokio::test]
async fn project_uploaded_source_is_previewed_and_updated_only_once() {
    use Operation::*;
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    transfer_config(&mut cfg, &root);
    for op in [Tree, ReadLines, TextSearch, Replace] {
        cfg.modules.common.functions.push(op.id()[7..].into());
    }
    let (mut c, id) = start(&cfg, &r).await;
    let path = "src/review.rs";
    let file = root.join(path);
    let original = "aaa\r\nlet msg = \"更新前\";\r\n";
    let upload = put(&mut c, &id, path, original.as_bytes()).await;
    let tree = call(&mut c, &id, Tree, json!({"path":"src"})).await;
    assert_eq!(tree["entries"][0]["path"], path);
    let hits = call(
        &mut c,
        &id,
        TextSearch,
        json!({"paths":[path],"query":"更新前"}),
    )
    .await;
    let rev = &hits["files"][0]["sha256"];
    assert_eq!(*rev, upload["sha256"]);
    let args = json!({"path":path,"expected_sha256":rev,"old_text":"更新前","new_text":"ok"});
    let preview = call(&mut c, &id, Replace, args.clone()).await;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["line"], 2);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    let tool = "common__filesystem__file__replace";
    for old in ["aa", "absent", "", "ok"] {
        let bad=c.call(tool,json!({"task_id":id,"path":path,"expected_sha256":rev,"old_text":old,"new_text":"ok","dry_run":false})).await;
        if old.is_empty() || old == "ok" {
            assert_eq!(bad["error"]["code"], -32602);
        } else {
            assert_eq!(bad["result"]["structuredContent"]["code"], "EDIT_CONFLICT");
            assert_eq!(bad["result"]["structuredContent"]["retryable"], false);
        }
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    let mut commit = args;
    commit["dry_run"] = json!(false);
    let applied = call(&mut c, &id, Replace, commit.clone()).await;
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["sha256"], preview["sha256"]);
    let read = call(
        &mut c,
        &id,
        ReadLines,
        json!({"path":path,"expected_sha256":applied["sha256"]}),
    )
    .await;
    assert_eq!(read["text"], "aaa\r\nlet msg = \"ok\";\r\n");
    commit["task_id"] = id;
    let retry = c.call(tool, commit.clone()).await;
    assert_eq!(
        retry["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
    std::fs::hard_link(&file, root.join("also")).unwrap();
    let denied = c.call(tool, commit).await;
    assert_eq!(denied["result"]["structuredContent"]["code"], "PATH_DENIED");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), read["text"]);
}

#[tokio::test]
async fn project_tools_require_individual_grants_and_share_workspace_claims() {
    use Operation::*;
    use mcp_registry::{Mode, Request};
    let (tmp, mut cfg, r) = fixture();
    cfg.modules.common.functions = vec!["filesystem.file.read_lines".into()];
    assert!(mcp_permission::Policy::build(&cfg, &r).is_err());
    cfg.modules.common.workspace_root = Some(tmp.path().join("input"));
    let (mut c, id) = start(&cfg, &r).await;
    let list = c.rpc("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "common__filesystem__file__read_lines")
    );
    for op in [Tree, TextSearch, Replace] {
        let name = op.id().replace('.', "__");
        assert!(!tools.iter().any(|t| t["name"] == name));
        assert_eq!(
            c.call(&name, json!({"task_id":id})).await["error"]["code"],
            -32601
        );
        cfg.modules.common.functions.push(op.id()[7..].into());
    }
    let policy = mcp_permission::Policy::build(&cfg, &r).unwrap();
    let claim = |op| {
        policy
            .authorize(Request::Operation(op, json!({})))
            .unwrap()
            .claim()
    };
    let writer = claim(Replace);
    assert_eq!(writer.mode, Mode::Exclusive);
    for op in [Tree, TextSearch, ReadLines] {
        let read = claim(op);
        assert_eq!(read.mode, Mode::SharedRead);
        assert!(read.conflicts(writer));
    }
}

#[tokio::test]
async fn project_create_is_separate_bounded_and_never_replaces() {
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    cfg.modules.common.workspace_root = Some(root.clone());
    cfg.modules.common.functions = vec!["filesystem.file.create".into()];
    let tool = "common__filesystem__project__create_file";
    let (mut c, id) = start(&cfg, &r).await;
    assert_eq!(
        c.call(tool, json!({"task_id":id})).await["error"]["code"],
        -32601
    );
    cfg.modules.common.functions = vec!["filesystem.project.create_file".into()];
    let (mut c, id) = start(&cfg, &r).await;
    let path = "pkg/src/main.py";
    let mut args = json!({"task_id":id,"path":path,"text":"測試"});
    assert_eq!(
        c.call(tool, args.clone()).await["result"]["structuredContent"]["code"],
        "PATH_DENIED"
    );
    args["create_parents"] = json!(true);
    for bad in [
        "pkg/../x",
        "pkg/aux.txt",
        "pkg/src/.env",
        "pkg//x",
        "pkg/logs:stream",
    ] {
        args["path"] = json!(bad);
        assert_eq!(
            c.call(tool, args.clone()).await["result"]["structuredContent"]["code"],
            "PATH_DENIED"
        );
    }
    assert!(!root.join("pkg").exists());
    args["path"] = json!(path);
    args["text"] = json!("測".repeat(21846));
    assert_eq!(c.call(tool, args.clone()).await["error"]["code"], -32602);
    assert!(!root.join("pkg").exists());
    args["text"] = json!("測試");
    let saved = call(&mut c, &id, Operation::ProjectCreate, args.clone()).await;
    assert_eq!(saved["bytes"], 6);
    args["text"] = json!("replacement");
    assert_eq!(
        c.call(tool, args.clone()).await["result"]["structuredContent"]["code"],
        "PATH_DENIED"
    );
    assert_eq!(std::fs::read_to_string(root.join(path)).unwrap(), "測試");
    let empty = call(
        &mut c,
        &id,
        Operation::ProjectCreate,
        json!({"path":"pkg/empty","text":""}),
    )
    .await;
    assert_eq!(
        empty["sha256"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&cfg.logging.directory, root.join("alias")).unwrap();
        args["path"] = json!("alias/x");
        assert_eq!(
            c.call(tool, args).await["result"]["structuredContent"]["code"],
            "PATH_DENIED"
        );
        assert!(!cfg.logging.directory.join("x").exists());
    }
}

#[cfg(target_os = "linux")]
mod python;

#[tokio::test]
async fn project_batch_preflights_every_revision_and_requires_both_grants() {
    use Operation::*;
    let (tmp, mut cfg, r) = fixture();
    let root = tmp.path().join("input");
    cfg.modules.common.workspace_root = Some(root.clone());
    cfg.modules.common.functions = vec!["filesystem.project.apply_changes".into()];
    assert!(Router::new(&cfg, &r, Arc::new(TestLog::default())).is_err());
    cfg.modules.common.functions = vec!["filesystem.file.replace".into()];
    let (mut c, id) = start(&cfg, &r).await;
    let tool = "common__filesystem__project__apply_changes";
    assert_eq!(
        c.call(tool, json!({"task_id":id})).await["error"]["code"],
        -32601
    );
    cfg.modules.common.functions.extend([
        "filesystem.project.apply_changes".into(),
        "filesystem.project.create_file".into(),
    ]);
    let log = Arc::new(TestLog::default());
    let mut c = Client::connect(Router::new(&cfg, &r, log.clone()).unwrap(), log.clone()).await;
    let id =
        c.call("task_create", json!({})).await["result"]["structuredContent"]["task_id"].clone();
    let mut edits = vec![];
    for i in 0..32 {
        let path = format!("src/file{i}");
        let file = call(
            &mut c,
            &id,
            ProjectCreate,
            json!({"path":path,"text":"before-private","create_parents":true}),
        )
        .await;
        edits.push(json!({"path":path,"expected_sha256":file["sha256"],"old_text":"before-private","new_text":"新"}));
    }
    let mut request = json!({"task_id":id,"changes":edits});
    let preview = call(&mut c, &id, ApplyChanges, request.clone()).await;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["changes"].as_array().unwrap().len(), 32);
    request["dry_run"] = json!(false);
    for (key, value, code) in [
        ("path", "../outside", "PATH_DENIED"),
        ("old_text", "missing", "EDIT_CONFLICT"),
        ("expected_sha256", &"0".repeat(64), "TARGET_CHANGED"),
    ] {
        let mut bad = request.clone();
        bad["changes"][31][key] = json!(value);
        assert_eq!(
            c.call(tool, bad).await["result"]["structuredContent"]["code"],
            code
        );
    }
    let mut invalid = edits[0].clone();
    invalid["dry_run"] = json!(false);
    let mut many = edits.clone();
    many.push(edits[0].clone());
    many[32]["path"] = json!("src/file32");
    for edits in [
        vec![],
        many,
        vec![invalid],
        vec![edits[0].clone(), edits[0].clone()],
    ] {
        assert_eq!(
            c.call(tool, json!({"task_id":id,"changes":edits})).await["error"]["code"],
            -32602
        );
    }
    for i in 0..32 {
        assert_eq!(
            std::fs::read_to_string(root.join(format!("src/file{i}"))).unwrap(),
            "before-private"
        );
    }
    let saved = call(&mut c, &id, ApplyChanges, request.clone()).await;
    for i in 0..32 {
        assert_eq!(
            std::fs::read_to_string(root.join(format!("src/file{i}"))).unwrap(),
            "新"
        );
        assert_eq!(
            saved["changes"][i]["sha256"],
            preview["changes"][i]["sha256"]
        );
    }
    assert_eq!(
        c.call(tool, request).await["result"]["structuredContent"]["code"],
        "TARGET_CHANGED"
    );
    let records = format!("{:?}", log.0.lock().unwrap());
    assert!(!records.contains("before-private") && !records.contains("src/file"));
}
