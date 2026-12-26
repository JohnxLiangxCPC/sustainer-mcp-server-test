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
        br#"fn main(){std::fs::write("artifact.bin",[0,1,2,255]).unwrap();}"#,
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
    for _ in 0..200 {
        if call(&mut c, &id, JobStatus, op.clone()).await["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await
    }
    let out = call(&mut c, &id, Output, op).await;
    assert_eq!(out["exit_code"], 0, "{out}");
    assert_eq!(out["stdout"], "persisted");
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
