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
