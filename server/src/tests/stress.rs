//! Bounded release workloads over one real MCP session. No network, terminal
//! or desktop. The counting journal keeps measurement memory independent of logs.
use super::*;
use mcp_logging::{Metrics, Status};
use std::time::Instant;

#[derive(Default)]
struct Counters {
    terminals: usize,
    completed: usize,
    cancelled: usize,
    metrics: Metrics,
}

#[derive(Default)]
struct CountLog(Mutex<Counters>);
impl Journal for CountLog {
    fn record(&self, _: Stream, r: Record) -> mcp_logging::Result<()> {
        let mut n = self.0.lock().unwrap();
        match r.event {
            Event::Terminal => n.terminals += 1,
            Event::TaskState if r.status == Some(Status::Completed) => n.completed += 1,
            Event::TaskState if r.status == Some(Status::Cancelled) => n.cancelled += 1,
            Event::Metrics => n.metrics = r.metrics.unwrap(),
            _ => {}
        }
        Ok(())
    }
}

#[derive(Default)]
struct Samples {
    latencies: Vec<Duration>,
    elapsed: Duration,
}
impl Samples {
    fn report(&mut self, name: &str) {
        self.latencies.sort_unstable();
        let n = self.latencies.len();
        let percentile = |p: usize| self.latencies[(n * p).div_ceil(100) - 1].as_micros();
        println!(
            "STRESS {name} n={n} seconds={:.4} calls_s={:.1} p50_us={} p95_us={} p99_us={} max_us={}",
            self.elapsed.as_secs_f64(),
            n as f64 / self.elapsed.as_secs_f64(),
            percentile(50),
            percentile(95),
            percentile(99),
            percentile(100)
        );
    }
}

struct Load {
    client: Client,
    log: Arc<CountLog>,
    sent: usize,
    samples: Samples,
}

impl Load {
    async fn start(cfg: &Config, registry: &ToolRegistry) -> Self {
        let log = Arc::new(CountLog::default());
        let router = Router::new(cfg, registry, log.clone()).unwrap();
        Self {
            client: Client::connect(router, log.clone()).await,
            log,
            sent: 0,
            samples: Samples::default(),
        }
    }

    // Requests within one wave can return out of order. Keep each request
    // wave below the duplex capacity, including when testing large replies.
    async fn wave(&mut self, name: &str, args: Vec<Value>) -> Vec<Value> {
        let start = Instant::now();
        let base = self.sent + 100;
        let mut times = Vec::new();
        let mut responses = vec![None; args.len()];
        let mut bytes = 0;
        for (i, arguments) in args.into_iter().enumerate() {
            let message = json!({"jsonrpc":"2.0","id":base+i,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}});
            bytes += message.to_string().len() + 1;
            assert!(bytes <= 8192);
            times.push(Instant::now());
            self.client.send(message).await;
            self.sent += 1;
        }
        for _ in 0..times.len() {
            let mut reply = self.client.receive().await;
            let i = reply["id"].as_u64().unwrap() as usize - base;
            self.samples.latencies.push(times[i].elapsed());
            assert!(reply["error"].is_null(), "{name}: {}", reply["error"]);
            let result = &mut reply["result"];
            assert!(result["_meta"]["sustainer/audit"].is_null());
            let data = result["structuredContent"].take();
            assert!(data.is_object());
            assert_eq!(
                result["isError"],
                data["code"] == "QUEUE_FULL",
                "{name}: {}",
                data["code"]
            );
            assert!(responses[i].replace(data).is_none(), "duplicate id");
        }
        self.samples.elapsed += start.elapsed();
        responses.into_iter().map(Option::unwrap).collect()
    }

    async fn one(&mut self, name: &str, args: Value) -> Value {
        self.wave(name, vec![args]).await.pop().unwrap()
    }

    fn check(&self, completed: usize, cancelled: usize) {
        let n = self.log.0.lock().unwrap();
        assert_eq!(
            (n.terminals, n.completed, n.cancelled),
            (self.sent, completed, cancelled)
        );
        assert_eq!(
            (
                n.metrics.resources,
                n.metrics.running_tasks,
                n.metrics.queue_depth,
                n.metrics.timeouts
            ),
            (0, 0, 0, 0)
        );
        println!(
            "CHECK calls={} completed={completed} cancelled={cancelled}",
            self.sent
        );
    }
}

fn scale() -> usize {
    let n = std::env::var("SUSTAINER_STRESS_SCALE").map_or(1, |s| s.parse().unwrap());
    assert!((1..=16).contains(&n));
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release stress: retained history, pipelined management and reads"]
async fn stress_history() {
    let (_dir, mut cfg, registry) = fixture();
    cfg.scheduler.max_concurrent_tasks = 16;
    let mut load = Load::start(&cfg, &registry).await;
    let mut first = None;
    for block in 0..4 * scale() {
        load.samples = Samples::default();
        for _ in 0..64 {
            let created = load.wave("task_create", vec![json!({}); 16]).await;
            let mut args = Vec::new();
            for item in created {
                assert_eq!(item["state"], "ready");
                let id = &item["task_id"];
                first.get_or_insert_with(|| id.clone());
                args.push(json!({"task_id":id}));
            }
            for (state, arg) in load
                .wave("task_status", args.clone())
                .await
                .iter()
                .zip(&args)
            {
                assert_eq!(state["task_id"], arg["task_id"]);
                assert_eq!(state["state"], "ready");
            }
            let files = args
                .iter()
                .map(|v| json!({"task_id":v["task_id"],"path":"bom.txt"}))
                .collect();
            for result in load.wave(READ, files).await {
                assert_eq!(result["text"], "R1,10k");
            }
            for (state, arg) in load
                .wave("task_finish", args.clone())
                .await
                .iter()
                .zip(&args)
            {
                assert_eq!(state["task_id"], arg["task_id"]);
                assert_eq!(state["state"], "completed");
            }
        }
        load.samples
            .report(&format!("history_{}", (block + 1) * 1024));
    }
    let result = load
        .one("task_finish", json!({"task_id":first.unwrap()}))
        .await;
    assert_eq!(result["state"], "completed");
    load.check(4096 * scale(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release stress: queue overload, cancellation, FIFO and recovery"]
async fn stress_queue() {
    let (_dir, mut cfg, registry) = fixture();
    cfg.scheduler.max_concurrent_tasks = 1;
    cfg.scheduler.queue_capacity = 16;
    let mut load = Load::start(&cfg, &registry).await;
    let rounds = 32 * scale();
    for _ in 0..rounds {
        let mut ids = Vec::new();
        for pos in 0..=16 {
            let item = load.one("task_create", json!({})).await;
            if pos == 0 {
                assert_eq!(item["state"], "ready");
            } else {
                assert_eq!(item["state"], "queued");
                assert_eq!(item["queue_position"], pos);
            }
            ids.push(json!({"task_id":item["task_id"]}));
        }
        for result in load.wave("task_create", vec![json!({}); 32]).await {
            assert_eq!(result["code"], "QUEUE_FULL");
            assert_eq!(result["retryable"], true);
        }
        let cancelled: Vec<_> = ids.iter().skip(2).step_by(2).cloned().collect();
        for result in load.wave("task_cancel", cancelled).await {
            assert_eq!(result["state"], "cancelled");
        }
        for (i, arg) in ids.into_iter().enumerate() {
            if i > 0 && i % 2 == 0 {
                continue;
            }
            assert_eq!(load.one("task_status", arg.clone()).await["state"], "ready");
            assert_eq!(load.one("task_finish", arg).await["state"], "completed");
        }
    }
    load.samples.report("queue");
    load.check(9 * rounds, 8 * rounds);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release stress: four readers, sixteen 1 MiB files and large downloads"]
async fn stress_project() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (dir, mut cfg, registry) = fixture();
    cfg.scheduler.max_concurrent_tasks = 4;
    let root = dir.path().join("input");
    cfg.modules.common.workspace_root = Some(root.clone());
    cfg.modules.common.functions = vec![
        "filesystem.text.search".into(),
        "transfer.download.chunk".into(),
    ];
    let paths: Vec<_> = (0..16).map(|i| format!("part{i}.txt")).collect();
    let data = "R1,10k!\n".repeat(131071) + "BOM-end\n";
    assert_eq!(data.len(), 1 << 20);
    for path in &paths {
        std::fs::write(root.join(path), &data).unwrap();
    }
    let mut load = Load::start(&cfg, &registry).await;
    let tasks = load.wave("task_create", vec![json!({}); 4]).await;
    for (name, query) in [("miss", "unknown"), ("sparse", "BOM-end"), ("dense", "10k")] {
        load.samples = Samples::default();
        for _ in 0..8 * scale() {
            let args = tasks
                .iter()
                .map(|t| json!({"task_id":t["task_id"],"paths":paths,"query":query}))
                .collect();
            for result in load.wave("common__filesystem__text__search", args).await {
                let files = result["files"].as_array().unwrap();
                assert_eq!(result["truncated"], name == "dense");
                match name {
                    "miss" => assert!(files.is_empty()),
                    "sparse" => {
                        assert_eq!(files.len(), 16);
                        for (f, path) in files.iter().zip(&paths) {
                            assert_eq!(f["path"], *path);
                            assert_eq!(
                                f["matches"],
                                json!([{"line":131072,"column":1,"snippet":"BOM-end","clipped":false}])
                            );
                        }
                    }
                    _ => assert_eq!(files[0]["matches"].as_array().unwrap().len(), 32),
                }
            }
        }
        load.samples.report(name);
    }
    load.samples = Samples::default();
    for _ in 0..4 * scale() {
        for offset in (0..data.len()).step_by(196608) {
            let args = tasks.iter().map(|t| json!({"task_id":t["task_id"],"path":paths[0],"offset":offset,"length":196608})).collect();
            for result in load.wave("common__transfer__download__chunk", args).await {
                let end = (offset + 196608).min(data.len());
                assert_eq!(result["next_offset"], end);
                assert_eq!(result["eof"], end == data.len());
                assert_eq!(
                    STANDARD.decode(result["data"].as_str().unwrap()).unwrap(),
                    &data.as_bytes()[offset..end]
                );
            }
        }
    }
    load.samples.report("download");
    for task in tasks {
        assert_eq!(
            load.one("task_finish", json!({"task_id":task["task_id"]}))
                .await["state"],
            "completed"
        );
    }
    load.check(4, 0);
}
