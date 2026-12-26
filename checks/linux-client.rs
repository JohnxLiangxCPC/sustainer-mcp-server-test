//! Exercises the release binary on disposable, root-provisioned CI fixtures only.
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::Duration,
};
const SERVER: &str = "target/release/sustainer-mcp-server";
const READ: &str = "common__filesystem__file__read";
const SCREEN: &str = "common__desktop__screen__capture";
const NEEDLE: &str = "private-test-marker-8923";
const STREAMS: [&str; 4] = ["audit", "tool", "system", "error"];

fn main() {
    assert_eq!(env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let dir = env::args().nth(1).unwrap();
    let suffix = dir.strip_prefix("/var/lib/mcp-native.").unwrap();
    assert!(suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_alphanumeric()));
    let root = Path::new(&dir);
    let md = root.symlink_metadata().unwrap();
    assert!(md.is_dir() && md.uid() == 0 && md.mode() & 0o022 == 0);
    let id = Command::new("id").arg("-u").output().unwrap();
    assert!(
        id.status.success()
            && String::from_utf8(id.stdout)
                .unwrap()
                .trim()
                .parse::<u32>()
                .unwrap()
                > 0
    );
    match env::args().nth(2).as_deref() {
        Some("streams") => {
            for s in STREAMS {
                let text = log(root, s);
                assert!(
                    !text.is_empty()
                        && !text.contains("outside-link")
                        && !text.contains("/var/lib/")
                );
                for e in events(&text) {
                    for f in ["request_id", "event", "status", "device_id", "duration_ms"] {
                        assert!(e.get(f).is_some());
                    }
                }
            }
        }
        Some("denials") => denials(root),
        Some("rpc") => exercise(root),
        _ => panic!("unknown check"),
    }
}

fn inode(p: &Path) -> u64 {
    p.symlink_metadata().unwrap().ino()
}
fn denials(root: &Path) {
    let check = root.join("check");
    let empty = check.join("empty");
    let target = check.join("fixture");
    let ids = || [inode(&check), inode(&empty), inode(&target)];
    let before = ids();
    let denied =
        |r: std::io::Result<()>| assert_eq!(r.unwrap_err().kind(), ErrorKind::PermissionDenied);
    denied(fs::remove_dir(&empty));
    denied(fs::rename(&check, root.join("moved")));
    denied(fs::rename(&empty, check.join("other")));
    denied(fs::remove_file(&target));
    denied(
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&target)
            .map(drop),
    );
    denied(fs::rename(&target, check.join("replacement")));
    assert_eq!(before, ids());
    let mut f = fs::OpenOptions::new().append(true).open(target).unwrap();
    f.write_all(b" appended").unwrap();
    f.sync_all().unwrap();
}

fn clean(text: &str, root: &Path) {
    for s in [NEEDLE, "R1,10k", "bom.txt", root.to_str().unwrap()] {
        assert!(!text.contains(s));
    }
}
fn events(s: &str) -> Vec<Value> {
    s.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
fn log(root: &Path, stream: &str) -> String {
    let out = Command::new("sudo")
        .args(["-n", "cat"])
        .arg(root.join(format!("logs/{stream}.log")))
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    clean(&text, root);
    text
}
fn mode(root: &Path, mode: &str) {
    assert!(
        Command::new("sudo")
            .args(["-n", "chmod", mode])
            .arg(root.join("logs"))
            .status()
            .unwrap()
            .success()
    );
}
fn service(root: &Path, cfg: &str) -> Command {
    let mut c = Command::new(SERVER);
    c.arg(root.join(format!("{cfg}.toml")))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    c
}
struct Client {
    child: Child,
    output: BufReader<ChildStdout>,
    seq: u32,
}
impl Client {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.seq += 1;
        let payload = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        writeln!(self.child.stdin.as_mut().unwrap(), "{payload}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let result: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(result["jsonrpc"], "2.0");
        assert_eq!(result["id"], self.seq);
        result
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
    }
    fn data(&mut self, name: &str, args: Value) -> Value {
        self.call(name, args)["result"]["structuredContent"].take()
    }
    fn start(root: &Path, cfg: &str, extra: &[&str]) -> Self {
        let mut child = service(root, cfg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut c = Self {
            child,
            output,
            seq: 0,
        };
        assert!(c.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}})).get("result").is_some());
        writeln!(
            c.child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        let list = c.rpc("tools/list", json!({}));
        let tools = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        let mut expected = vec!["task_create", "task_finish", "task_status", "task_cancel"];
        expected.extend_from_slice(extra);
        expected.sort_unstable();
        assert_eq!(tools, expected);
        c
    }
    fn finish(mut self, root: &Path) {
        drop(self.child.stdin.take());
        assert_eq!(self.output.fill_buf().unwrap().len(), 0);
        let out = self.child.wait_with_output().unwrap();
        assert!(out.status.success());
        clean(&String::from_utf8(out.stderr).unwrap(), root);
    }
}

fn exercise(root: &Path) {
    for level in ["trace", "error"] {
        let mut c = Client::start(root, level, &[READ]);
        assert_eq!(c.call(SCREEN, json!({}))["error"]["code"], -32601);
        assert_eq!(
            c.call("delete_logs", json!({"password":NEEDLE}))["error"]["code"],
            -32601
        );
        assert_eq!(
            c.call("task_create", json!({"password":NEEDLE}))["error"]["code"],
            -32602
        );
        let a = c.data("task_create", json!({}))["task_id"].take();
        let b = c.data("task_create", json!({}))["task_id"].take();
        assert_eq!(c.data("task_create", json!({}))["code"], "QUEUE_FULL");
        assert_eq!(
            c.data("task_status", json!({"task_id":b}))["state"],
            "queued"
        );
        assert_eq!(
            c.data("task_cancel", json!({"task_id":b}))["state"],
            "cancelled"
        );
        let deny = c.data(
            READ,
            json!({"task_id":a,"path":root.join("logs/audit.log")}),
        );
        assert_eq!(deny["code"], "PATH_DENIED");
        let request = deny["request_id"].as_str().unwrap();
        mode(root, "0775");
        let fault = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            c.data(READ, json!({"task_id":a,"path":"bom.txt"}))
        }));
        mode(root, "0755");
        assert_eq!(fault.unwrap()["code"], "AUDIT_UNAVAILABLE");
        assert_eq!(
            c.data(READ, json!({"task_id":a,"path":"bom.txt"}))["bytes"],
            6
        );
        let b = c.data("task_create", json!({}))["task_id"].take();
        thread::sleep(Duration::from_millis(1300));
        assert_eq!(
            c.data("task_status", json!({"task_id":b}))["state"],
            "expired"
        );
        assert_eq!(
            c.data("task_finish", json!({"task_id":a}))["state"],
            "completed"
        );
        c.finish(root);
        for s in STREAMS {
            let lines = events(&log(root, s));
            assert!(lines.iter().any(|e| e["event"] == "RECOVERY"));
            if s == "system" {
                assert!(
                    lines
                        .iter()
                        .any(|e| e["error_code"] == "PLATFORM_UNSUPPORTED")
                );
                assert!(lines.iter().any(|e| e["status"] == "expired"));
            } else {
                assert!(lines.iter().any(|e| e["request_id"] == request
                    && (s != "audit" || e["event"] == "LOG_PATH_PROTECTED")));
            }
        }
    }
    let mut c = Client::start(root, "disabled", &[]);
    assert_eq!(
        c.call(READ, json!({}))["error"],
        c.call("delete_logs", json!({}))["error"]
    );
    c.finish(root);
    println!("Allowlist switching, redaction, expiry, cancellation and audit recovery passed.");
    let run = "common__system__command__run";
    let mut c = Client::start(root, "command", &[READ, run]);
    let a = c.data("task_create", json!({}))["task_id"].take();
    let out = c.data(run, json!({"task_id":a,"profile":"check"}));
    assert_eq!(out["stdout"], NEEDLE);
    assert_eq!(out["exit_code"], 0);
    c.finish(root);
    for s in STREAMS {
        log(root, s);
    }
    println!("Headless Linux command profile and redaction verified.");
    let logs = root.join("logs");
    let sys = logs.join("system.log");
    let identity = || (inode(&logs), inode(&sys));
    let before_id = identity();
    let mut writer = Command::new("sudo")
        .args(["-n", "tee", "-a"])
        .arg(&sys)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(
        writer.stdin.take().unwrap(),
        "{}{}",
        log(root, "system").lines().next().unwrap(),
        " ".repeat(1048576)
    )
    .unwrap();
    assert!(writer.wait().unwrap().success());
    let mut before = log(root, "system");
    for _ in 0..2 {
        let mut c = Client::start(root, "rotation", &[READ]);
        let a = c.data("task_create", json!({}))["task_id"].take();
        assert_eq!(
            c.data("task_finish", json!({"task_id":a}))["state"],
            "completed"
        );
        c.finish(root);
        let after = log(root, "system");
        let lines = events(after.strip_prefix(&before).unwrap());
        assert_eq!(
            lines
                .iter()
                .filter(|e| e["event"] == "ROTATION_DUE")
                .count(),
            1
        );
        assert_eq!(lines.last().unwrap()["event"], "SHUTDOWN");
        assert_eq!(identity(), before_id);
        before = after;
    }
    for (cfg, err) in [
        (
            "overlap",
            "Invalid configuration at modules.common.read_roots",
        ),
        ("alias", "AUDIT_UNAVAILABLE"),
        ("unprotected", "AUDIT_UNAVAILABLE"),
    ] {
        let out = service(root, cfg).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty() && String::from_utf8(out.stderr).unwrap().contains(err));
    }
    assert!(
        root.join("unprotected")
            .read_dir()
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(identity(), before_id);
    println!("Linux rotation due, restart, alias, overlap and unprotected startup verified.");
}
