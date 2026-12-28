//! Optional interpretation of existing bounded command output. Never execute a
//! second command, infer success from the exit code alone, or trust partial text.
use serde_json::{Value, json};

#[derive(Default)]
struct Counts {
    suites: usize,
    ran: u64,
    failures: u64,
    errors: u64,
    skipped: u64,
    expected: u64,
    unexpected: u64,
    failed: bool,
    names: Vec<String>,
}

impl Counts {
    fn name(&mut self, text: &str) {
        if self.names.len() < 16 {
            self.names.push(text.chars().take(200).collect());
        }
    }

    fn unittest(&mut self, text: &str) -> Option<()> {
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if let Some(name) = line
                .strip_prefix("FAIL: ")
                .or_else(|| line.strip_prefix("ERROR: "))
            {
                self.name(name);
            }
            let Some(rest) = line.strip_prefix("Ran ") else {
                continue;
            };
            let (n, tail) = rest.split_once(' ')?;
            if !tail.starts_with("test in ") && !tail.starts_with("tests in ") {
                return None;
            }
            self.ran += count(n)?;
            let verdict = lines.find(|s| !s.trim().is_empty())?;
            let (status, fields) = verdict.split_once(" (").unwrap_or((verdict, ""));
            match status {
                "OK" => (),
                "FAILED" => self.failed = true,
                _ => return None,
            }
            if !fields.is_empty() {
                for item in fields.strip_suffix(')')?.split(", ") {
                    let (field, value) = item.split_once('=')?;
                    let target = match field {
                        "failures" => &mut self.failures,
                        "errors" => &mut self.errors,
                        "skipped" => &mut self.skipped,
                        "expected failures" => &mut self.expected,
                        "unexpected successes" => &mut self.unexpected,
                        _ => return None,
                    };
                    *target += count(value)?;
                }
            }
            self.suites += 1;
        }
        Some(())
    }

    fn cargo(&mut self, text: &str) -> Option<()> {
        for line in text.lines() {
            if let Some(name) = line
                .strip_prefix("test ")
                .and_then(|s| s.strip_suffix(" ... FAILED"))
            {
                self.name(name);
            }
            let Some(rest) = line.strip_prefix("test result: ") else {
                continue;
            };
            let (verdict, fields) = rest.split_once(". ")?;
            match verdict {
                "ok" => (),
                "FAILED" => self.failed = true,
                _ => return None,
            }
            let mut fields = fields.split("; ");
            let passed = count(fields.next()?.strip_suffix(" passed")?)?;
            let failed = count(fields.next()?.strip_suffix(" failed")?)?;
            self.skipped += count(fields.next()?.strip_suffix(" ignored")?)?;
            self.ran += passed + failed;
            self.failures += failed;
            self.suites += 1;
        }
        Some(())
    }
}

// Each stream is capped at 64 KiB. Bound individual counters before summing.
fn count(s: &str) -> Option<u64> {
    s.parse::<u32>().ok().map(u64::from)
}

pub(super) fn summarize(format: &str, result: &Value) -> Value {
    let unavailable = |status| json!({"format":format,"status":status});
    if result["state"] == "running" {
        return unavailable("running");
    }
    if result["state"] != "completed" || result["truncated"] != false {
        return unavailable("incomplete");
    }
    let mut c = Counts::default();
    for key in ["stdout", "stderr"] {
        let text = result[key].as_str().unwrap_or_default();
        let parsed = match format {
            "unittest" => c.unittest(text),
            "cargo" => c.cargo(text),
            _ => None,
        };
        if parsed.is_none() {
            return unavailable("unrecognized");
        }
    }
    if c.suites == 0 {
        return unavailable("unrecognized");
    }
    let status = if c.failed || result["exit_code"] != 0 || c.failures + c.errors + c.unexpected > 0
    {
        "failed"
    } else if c.ran == 0 || (format == "unittest" && c.ran <= c.skipped) {
        "no_tests"
    } else {
        "passed"
    };
    json!({"format":format,"status":status,"suites":c.suites,"ran":c.ran,
        "failures":c.failures,"errors":c.errors,"skipped":c.skipped,
        "expected_failures":c.expected,"unexpected_successes":c.unexpected,
        "failure_names":c.names})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_pass_missing_truncated_failed_or_empty_suites() {
        let mut r = json!({"state":"completed","exit_code":0,"truncated":false,"stdout":""});
        assert_eq!(summarize("cargo", &r)["status"], "unrecognized");
        r["stderr"] = json!("Ran 1 test in 0.1s\r\n\r\nOK (skipped=1)\r\n");
        assert_eq!(summarize("unittest", &r)["status"], "no_tests");
        r["stderr"] = json!("Ran 12 tests in 0.1s\n\nOK\n");
        r["exit_code"] = json!(1);
        assert_eq!(summarize("unittest", &r)["status"], "failed");
        r["exit_code"] = json!(0);
        r["truncated"] = json!(true);
        assert_eq!(summarize("unittest", &r)["status"], "incomplete");
        r["state"] = json!("running");
        assert_eq!(summarize("unittest", &r)["status"], "running");
    }

    #[test]
    fn aggregate_cargo_suites_and_preserve_failure_names() {
        let text = "test result: ok. 4 passed; 0 failed; 2 ignored; 0 measured;\ntest module::case ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured;\n";
        let report = summarize(
            "cargo",
            &json!({"state":"completed","exit_code":0,"truncated":false,"stdout":text}),
        );
        assert_eq!(report["status"], "failed");
        assert_eq!(report["ran"], 5);
        assert_eq!(report["skipped"], 2);
        assert_eq!(report["failure_names"], json!(["module::case"]));
    }
}
