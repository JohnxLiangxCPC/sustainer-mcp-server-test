//! Native acceptance against the actual executable. Positive cases require the
//! isolated deployment in docs/deployment.md and are explicitly opt-in.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
};

const SERVER: &str = env!("CARGO_BIN_EXE_sustainer-mcp-server");
const READ: &str = "common__filesystem__file__read";

#[test]
fn untrusted_configuration_refuses_startup_without_protocol_output() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("untrusted-secret.toml");
    std::fs::write(&config, "password = 'secret-value'").unwrap();
    let result = Command::new(SERVER)
        .arg(config)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!result.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("secret"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

struct Session {
    child: Child,
    reader: BufReader<ChildStdout>,
    next_id: u32,
}

impl Session {
    fn start() -> Self {
        let config = std::env::var_os("SUSTAINER_TEST_CONFIG")
            .expect("provide the isolated configuration path");
        let mut child = Command::new(SERVER)
            .arg(config)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut s = Self {
            child,
            reader,
            next_id: 0,
        };
        s.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
        writeln!(
            s.child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        s
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let msg = json!({"jsonrpc":"2.0","id":self.next_id,"method":method,"params":params});
        writeln!(self.child.stdin.as_mut().unwrap(), "{msg}").unwrap();
        let mut line = String::new();
        assert_ne!(
            self.reader.read_line(&mut line).unwrap(),
            0,
            "server closed before responding"
        );
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.next_id);
        assert!(
            response.get("result").is_some(),
            "unexpected protocol error"
        );
        response["result"].clone()
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        let result = self.rpc("tools/call", json!({"name":name,"arguments":args}));
        assert!(
            result["_meta"]["sustainer/audit"].is_null(),
            "terminal audit failed"
        );
        result
    }
    fn create(&mut self) -> Value {
        let created = self.call("task_create", json!({}));
        assert_eq!(created["structuredContent"]["state"], "ready");
        created["structuredContent"]["task_id"].clone()
    }
    fn finish(mut self, id: Value) {
        let done = self.call("task_finish", json!({"task_id":id}));
        assert_eq!(done["structuredContent"]["state"], "completed");
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
#[ignore = "requires administrator-provisioned isolated logs and a six-byte read fixture"]
fn deployed_file_read_and_recovery() {
    let mut s = Session::start();
    let list = s.rpc("tools/list", json!({}));
    assert!(
        list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == READ)
    );
    let id = s.create();
    for (path, code) in [
        ("outside-link", "PATH_DENIED"),
        ("oversized.txt", "READ_LIMIT_EXCEEDED"),
    ] {
        let result = s.call(READ, json!({"task_id":id,"path":path}));
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["code"], code);
    }
    let body = s.call(READ, json!({"task_id":id,"path":"bom.txt"}));
    assert_eq!(body["isError"], false);
    assert_eq!(body["structuredContent"]["bytes"], 6);
    assert!(body["structuredContent"]["text"] == "R1,10k");
    assert!(body["content"][0]["text"] == "R1,10k");
    s.finish(id);
}

#[test]
#[ignore = "requires the isolated protected single-slot read fixture"]
fn deployed_task_stress() {
    let mut s = Session::start();
    let start = std::time::Instant::now();
    let mut first = None;
    let mut elapsed = Vec::new();
    for _ in 0..256 {
        let cycle = std::time::Instant::now();
        let id = s.create();
        first.get_or_insert_with(|| id.clone());
        let args = json!({"task_id":id});
        let status = s.call("task_status", args.clone());
        assert_eq!(status["structuredContent"]["state"], "ready");
        let read = s.call(READ, json!({"task_id":id,"path":"bom.txt"}));
        assert_eq!(read["structuredContent"]["text"], "R1,10k");
        let done = s.call("task_finish", args);
        assert_eq!(done["structuredContent"]["state"], "completed");
        elapsed.push(cycle.elapsed());
    }
    let wall = start.elapsed();
    elapsed.sort_unstable();
    println!(
        "DEPLOYED calls=1024 seconds={:.4} calls_s={:.1} cycle_p95_us={}",
        wall.as_secs_f64(),
        1024.0 / wall.as_secs_f64(),
        elapsed[243].as_micros()
    );
    s.finish(first.unwrap());
}

#[cfg(windows)]
#[test]
#[ignore = "requires an isolated interactive Windows session displaying the acceptance pattern"]
fn deployed_primary_display() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut s = Session::start();
    let id = s.create();
    let result = s.call("common__desktop__screen__capture", json!({"task_id":id}));
    assert_eq!(result["isError"], false);
    let image = &result["content"][0];
    assert_eq!(image["mimeType"], "image/png");
    let png = STANDARD.decode(image["data"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    for (name, offset) in [("width", 16), ("height", 20)] {
        let size = u32::from_be_bytes(png[offset..offset + 4].try_into().unwrap());
        assert!(size > 0);
        assert_eq!(result["structuredContent"][name], size);
    }
    s.finish(id);
}

/// Requires a disposable Linux worker with an empty workspace and a trusted
/// system Python. No host file API writes to the server's workspace.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated Python build deployment"]
fn deployed_python_project() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut s = Session::start();
    let id = s.create();
    let mut invoke = |op: &str, mut args: Value| {
        args["task_id"] = id.clone();
        let result = s.call(&format!("common__{}", op.replace('.', "__")), args);
        assert_eq!(result["isError"], false, "failed operation {op}");
        result["structuredContent"].clone()
    };
    let path = "smoke/parts.py";
    let create = "filesystem.project.create_file";
    let initial = invoke(
        create,
        json!({"path":path,"create_parents":true,
        "text":"def refs(row):\n    return row.split(',')\n"}),
    );
    invoke(
        create,
        json!({"path":"smoke/test_parts.py","text":concat!(
        "import unittest, parts\n",
        "class Parts(unittest.TestCase):\n",
        "    def test_group(self):\n",
        "        self.assertEqual(parts.refs('R1, R2'), ['R1', 'R2'])\n")}),
    );
    let sid = invoke("terminal.session.create", json!({"shell":"sh"}))["session_id"].clone();
    invoke(
        "terminal.directory.set",
        json!({"session_id":sid,"path":"smoke"}),
    );
    let test =
        json!({"session_id":sid,"command":"python3 -B -m unittest -v","test_format":"unittest"});
    let red = invoke("terminal.command.execute", test.clone());
    assert_eq!(red["exit_code"], 1);
    assert_eq!(red["test_report"]["status"], "failed");
    assert_eq!(red["test_report"]["failures"], 1);
    assert!(red["stderr"].as_str().unwrap().contains("AssertionError"));
    let current = invoke("filesystem.file.read_lines", json!({"path":path}));
    assert_eq!(initial["sha256"], current["sha256"]);
    let mut patch = json!({"path":path,"expected_sha256":current["sha256"],
        "old_text":"row.split(',')","new_text":"[ref.strip() for ref in row.split(',')]"});
    let preview = invoke("filesystem.file.replace", patch.clone());
    assert_eq!(preview["applied"], false);
    patch["dry_run"] = json!(false);
    let updated = invoke("filesystem.file.replace", patch);
    assert_eq!(updated["applied"], true);
    assert_eq!(updated["sha256"], preview["sha256"]);
    let green = invoke("terminal.command.execute", test);
    assert_eq!(green["exit_code"], 0);
    assert_eq!(green["test_report"]["status"], "passed");
    assert_eq!(green["test_report"]["ran"], 1);
    assert!(green["stderr"].as_str().unwrap().contains("Ran 1 test"));
    let run = invoke(
        "terminal.command.execute",
        json!({"session_id":sid,"command":
        "python3 -B -c \"import parts; print(len(parts.refs('R1, R2')))\" > count.txt"}),
    );
    assert_eq!(run["exit_code"], 0);
    let file = invoke(
        "transfer.download.chunk",
        json!({"path":"smoke/count.txt","offset":0}),
    );
    assert_eq!(
        STANDARD.decode(file["data"].as_str().unwrap()).unwrap(),
        b"2\n"
    );
    invoke("terminal.session.close", json!({"session_id":sid}));
    s.finish(id);
}
