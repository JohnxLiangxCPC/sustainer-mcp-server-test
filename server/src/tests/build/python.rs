//! Optional, offline development replay. The client only reads its own source
//! fixtures and saves downloaded bytes. The server owns a fresh workspace.
use super::*;
use Operation::*;
use std::{fs, path::PathBuf};

const SOURCES: &[&str] = &[
    "app/__main__.py",
    "app/bom_review/__init__.py",
    "app/bom_review/core.py",
    "app/bom_review/report.py",
    "tests/test_review.py",
    "samples/old.csv",
    "samples/new.csv",
    "README.md",
];
const CORE: &str = "bom-review/app/bom_review/core.py";

async fn execute(c: &mut Client, id: &Value, sid: &Value, script: &str, expected: i64) -> Value {
    let result = call(c, id, Execute, json!({"session_id":sid,"command":script})).await;
    assert_eq!(result["truncated"], false);
    assert_eq!(result["exit_code"], expected, "{result}");
    result
}

#[tokio::test]
#[ignore = "executes the trusted Python example in an isolated Linux workspace"]
async fn develop_bom_review() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/bom-review");
    let (tmp, mut cfg, r) = fixture();
    let work = tmp.path().join("work");
    fs::create_dir(&work).unwrap();
    shells(&mut cfg, &work);
    cfg.modules.common.functions = [
        ProjectCreate,
        Tree,
        TextSearch,
        ReadLines,
        Replace,
        SessionCreate,
        SetDir,
        Execute,
        SessionClose,
        Digest,
        Download,
    ]
    .map(|op| op.id()[7..].to_owned())
    .into();
    let (mut c, id) = start(&cfg, &r).await;
    let src = fs::read_to_string(source.join("app/bom_review/core.py")).unwrap();
    for name in SOURCES {
        let mut body = fs::read_to_string(source.join(name)).unwrap();
        if *name == "app/bom_review/core.py" {
            // Reproduce the initial CSV reader before the BOM regression fix.
            body = body.replacen("utf-8-sig", "utf-8", 1);
        }
        let saved = call(
            &mut c,
            &id,
            ProjectCreate,
            json!({"path":format!("bom-review/{name}"),"create_parents":true,"text":body}),
        )
        .await;
        assert_eq!(saved["bytes"], body.len());
    }
    let tree = call(&mut c, &id, Tree, json!({"path":"bom-review","depth":4})).await;
    assert_eq!(
        tree["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["type"] == "file")
            .count(),
        SOURCES.len()
    );
    let sid = call(&mut c, &id, SessionCreate, json!({"shell":"sh"})).await["session_id"].clone();
    call(
        &mut c,
        &id,
        SetDir,
        json!({"session_id":sid,"path":"bom-review"}),
    )
    .await;
    let version = execute(&mut c, &id, &sid, "python3 --version", 0).await;
    println!(
        "MCP created {} sources. Interpreter {}",
        SOURCES.len(),
        version["stdout"]
    );
    let suite = "python3 -B -m unittest discover -s tests -v";
    let failed = execute(&mut c, &id, &sid, suite, 1).await;
    let errors = failed["stderr"].as_str().unwrap();
    assert!(
        errors.contains("test_utf8_bom") && errors.contains("FAILED"),
        "{errors}"
    );
    println!("Initial suite: {}", errors.lines().last().unwrap());
    let hits = call(
        &mut c,
        &id,
        TextSearch,
        json!({"paths":[CORE],"query":"utf-8"}),
    )
    .await;
    let rev = &hits["files"][0]["sha256"];
    let line = &hits["files"][0]["matches"][0]["line"];
    let read = call(
        &mut c,
        &id,
        ReadLines,
        json!({"path":CORE,"start_line":line,"limit":1,"expected_sha256":rev}),
    )
    .await;
    assert!(read["text"].as_str().unwrap().contains("utf-8"));
    let mut patch =
        json!({"path":CORE,"expected_sha256":rev,"old_text":"utf-8","new_text":"utf-8-sig"});
    let preview = call(&mut c, &id, Replace, patch.clone()).await;
    assert_eq!(preview["applied"], false);
    patch["dry_run"] = json!(false);
    let saved = call(&mut c, &id, Replace, patch).await;
    assert_eq!(saved["sha256"], preview["sha256"]);
    assert_eq!(saved["applied"], true);
    let fixed = call(
        &mut c,
        &id,
        ReadLines,
        json!({"path":CORE,"expected_sha256":saved["sha256"]}),
    )
    .await;
    assert_eq!(fixed["text"], src);
    let green = execute(&mut c, &id, &sid, suite, 0).await;
    println!(
        "After MCP preview and edit at line {line}: {}",
        green["stderr"].as_str().unwrap()
    );
    execute(
        &mut c,
        &id,
        &sid,
        "python3 -B -m zipapp app -o bom-review.pyz",
        0,
    )
    .await;
    let run=execute(&mut c,&id,&sid,"python3 -B bom-review.pyz samples/old.csv samples/new.csv --json changes.json --html changes.html",0).await;
    println!("Packaged CLI: {}", run["stdout"]);
    execute(&mut c,&id,&sid,"python3 -B -m zipfile -c bom-review.zip app tests samples README.md bom-review.pyz changes.html changes.json",0).await;
    call(&mut c, &id, SessionClose, json!({"session_id":sid})).await;
    let out = std::env::var_os("SUSTAINER_DEMO_OUTPUT").map(PathBuf::from);
    if let Some(dir) = &out {
        fs::create_dir(dir).unwrap();
    }
    let mut sums = String::new();
    for file in [
        "bom-review.zip",
        "bom-review.pyz",
        "changes.html",
        "changes.json",
    ] {
        let path = format!("bom-review/{file}");
        let info = call(&mut c, &id, Digest, json!({"path":path})).await;
        assert!(info["size"].as_u64().unwrap() <= 4 * 1024 * 1024);
        let mut bytes = Vec::new();
        loop {
            let chunk = call(
                &mut c,
                &id,
                Download,
                json!({"path":path,"offset":bytes.len(),"length":4096}),
            )
            .await;
            bytes.extend(STANDARD.decode(chunk["data"].as_str().unwrap()).unwrap());
            assert_eq!(chunk["next_offset"], bytes.len());
            if chunk["eof"] == true {
                break;
            }
            assert!(!chunk["data"].as_str().unwrap().is_empty());
        }
        assert_eq!(info["size"], bytes.len());
        if file == "changes.json" {
            let report: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                report["summary"],
                json!({"added":2,"removed":1,"changed":3,"unchanged":2})
            );
        }
        sums.push_str(&format!("{}  {file}\n", info["sha256"].as_str().unwrap()));
        if let Some(dir) = &out {
            fs::write(dir.join(file), bytes).unwrap();
        }
    }
    assert_eq!(
        c.call("task_finish", json!({"task_id":id})).await["result"]["structuredContent"]["state"],
        "completed"
    );
    if let Some(dir) = out {
        fs::write(dir.join("SHA256SUMS"), &sums).unwrap();
    }
    println!("MCP download digests:\n{sums}");
}
