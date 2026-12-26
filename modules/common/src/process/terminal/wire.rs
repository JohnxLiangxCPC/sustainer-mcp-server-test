//! Pipes rather than a PTY. Mark both streams independently so stderr from
//! one command is never mistaken for completion of the next.
use super::*;
use std::io::Write;
use std::sync::mpsc::{Receiver, SyncSender};
type Block = (usize, Vec<u8>);

pub(super) struct Shell {
    _group: Group,
    input: SyncSender<String>,
    output: Receiver<Block>,
}

fn drain(mut source: impl Read + Send + 'static, index: usize, tx: SyncSender<Block>) {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            let n = source.read(&mut buf).unwrap_or(0);
            if tx.send((index, buf[..n].to_vec())).is_err() || n == 0 {
                break;
            }
        }
    });
}

impl Shell {
    pub(super) fn start(
        name: &str,
        program: &Program,
        dir: &Path,
        extra: &[PathBuf],
    ) -> Result<Self, ToolError> {
        let mut cmd = command(program);
        let mut path = extra.to_vec();
        #[cfg(windows)]
        {
            let sys = PathBuf::from(std::env::var_os("SystemRoot").ok_or(ProgramFailed)?)
                .join("System32");
            path.push(sys.clone());
            if matches!(
                name,
                "powershell"
                    | "stock"
                    | "string"
                    | "buffer"
                    | "direct"
                    | "location"
                    | "host"
                    | "native"
                    | "expr"
                    | "pwsh"
            ) {
                // env_clear also removes the PowerShell installation search paths.
                // Limit auto-loading to modules shipped next to the approved shell.
                let home = program.executable.parent().ok_or(ProgramFailed)?;
                path.push(home.to_owned());
                cmd.env("PSModulePath", home.join("Modules"));
                for key in [
                    "ProgramFiles",
                    "ProgramData",
                    "USERPROFILE",
                    "LOCALAPPDATA",
                    "APPDATA",
                ] {
                    if let Some(value) = std::env::var_os(key) {
                        cmd.env(key, value);
                    }
                }
            }
            cmd.env("ComSpec", sys.join("cmd.exe")).env("PROMPT", "$H");
        }
        #[cfg(target_os = "linux")]
        path.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        let args: &[&str] = match name {
            "cmd" => &["/d", "/q", "/v:off"],
            // -Command - may defer compound statements until EOF. Own the
            // line loop and dot-source each complete frame in the same scope.
            "powershell" | "stock" | "string" | "buffer" | "direct" | "location" | "host"
            | "native" | "expr" | "pwsh" => &[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                concat!(
                    "$mcpIn = [IO.StreamReader]::new([Console]::OpenStandardInput(), [Text.Encoding]::ASCII); ",
                    "$mcpOut = [IO.StreamWriter]::new([Console]::OpenStandardOutput(), [Text.UTF8Encoding]::new($false)); ",
                    "$mcpErr = [IO.StreamWriter]::new([Console]::OpenStandardError(), [Text.UTF8Encoding]::new($false)); ",
                    "$mcpOut.AutoFlush = $true; $mcpErr.AutoFlush = $true; ",
                    "[Console]::SetIn([IO.TextReader]::Null); [Console]::SetOut($mcpOut); [Console]::SetError($mcpErr); ",
                    "while ($null -ne ($mcpFrame = $mcpIn.ReadLine())) { . ([ScriptBlock]::Create($mcpFrame)) }"
                ),
            ],
            "bash" => &["--noprofile", "--norc"],
            "sh" | "dash" => &[],
            _ => return Err(InvalidArguments),
        };
        cmd.args(args)
            .env(
                "PATH",
                std::env::join_paths(path).map_err(|_| ProgramFailed)?,
            )
            .env("HOME", dir)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut group = Group::spawn(&mut cmd)?;
        let (tx, output) = mpsc::sync_channel(32);
        drain(
            group.child.stdout.take().ok_or(ProgramFailed)?,
            0,
            tx.clone(),
        );
        drain(group.child.stderr.take().ok_or(ProgramFailed)?, 1, tx);
        let (input, rx) = mpsc::sync_channel::<String>(1);
        let mut stdin = group.child.stdin.take().ok_or(ProgramFailed)?;
        thread::spawn(move || {
            for frame in rx {
                if stdin
                    .write_all(frame.as_bytes())
                    .and_then(|_| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            _group: group,
            input,
            output,
        })
    }

    pub(super) fn run(
        &self,
        name: &str,
        script: &str,
        job: &Job,
        deadline: Instant,
    ) -> Result<i32, &'static str> {
        let nonce = Uuid::new_v4().simple().to_string();
        let start = format!("__begin_{nonce}__");
        let end = format!("__end_{nonce}__");
        let frame = match name {
            "cmd" => {
                if script.contains(['\n', '\r']) || script.len() > 7600 {
                    return Err("invalid_command");
                }
                format!(
                    "@echo {start}\r\n@echo {start} 1>&2\r\n{script}\r\n@echo {end}%errorlevel%\r\n@echo {end}0 1>&2\r\n"
                )
            }
            "powershell" | "stock" | "string" | "buffer" | "direct" | "location" | "host"
            | "native" | "expr" | "pwsh" => {
                use base64::{Engine, engine::general_purpose::STANDARD};
                let enc = STANDARD.encode(script);
                format!(
                    "$ProgressPreference='SilentlyContinue'; [Console]::Out.WriteLine('{start}'); [Console]::Error.WriteLine('{start}'); $global:LASTEXITCODE=0; try {{ . ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{enc}')))) | ForEach-Object {{ [Console]::Out.WriteLine($_) }}; $mcpOk=$?; $mcpExit=if ($LASTEXITCODE) {{$LASTEXITCODE}} elseif ($mcpOk) {{0}} else {{1}} }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); $mcpExit=1 }}; [Console]::Out.WriteLine('{end}'+$mcpExit); [Console]::Error.WriteLine('{end}0')\r\n"
                )
            }
            _ => {
                let script = script.replace('\'', "'\\''");
                format!(
                    "printf '{start}\\n'; printf '{start}\\n' >&2; eval '{script}' </dev/null; printf '{end}%s\\n' \"$?\"; printf '{end}0\\n' >&2\n"
                )
            }
        };
        let frame = match name {
            "string" => frame.replace("WriteLine($_)", "WriteLine([string]$_)"),
            "buffer" => frame
                .replace("try { . ", "try { $mcpData = . ")
                .replace(" | ForEach-Object { [Console]::Out.WriteLine($_) }", "")
                .replace(
                    "$mcpOk=$?;",
                    "$mcpOk=$?; foreach($v in $mcpData){[Console]::Out.WriteLine([string]$v)};",
                ),
            "direct" => frame.replace(" | ForEach-Object { [Console]::Out.WriteLine($_) }", ""),
            _ => frame,
        };
        self.input.try_send(frame).map_err(|_| "closed")?;
        let mut pipes = [Parser::default(), Parser::default()];
        loop {
            if job.stop.load(Ordering::Acquire) {
                return Err("cancelled");
            }
            if Instant::now() >= deadline {
                return Err("timed_out");
            }
            let (index, data) = match self.output.recv_timeout(Duration::from_millis(20)) {
                Ok(block) => block,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => return Err("closed"),
            };
            if data.is_empty() {
                return Err("closed");
            }
            pipes[index].feed(&data, start.as_bytes(), end.as_bytes(), |chunk| {
                job.append(index, chunk)
            })?;
            if let (Some(code), Some(_)) = (pipes[0].code, pipes[1].code) {
                return Ok(code);
            }
        }
    }
}

#[derive(Default)]
struct Parser {
    tail: Vec<u8>,
    started: bool,
    code: Option<i32>,
}
impl Parser {
    fn feed(
        &mut self,
        data: &[u8],
        start: &[u8],
        end: &[u8],
        mut append: impl FnMut(&[u8]),
    ) -> Result<(), &'static str> {
        if self.code.is_some() {
            return Ok(());
        }
        self.tail.extend_from_slice(data);
        loop {
            let marker = if self.started { end } else { start };
            let Some(at) = self.tail.windows(marker.len()).position(|w| w == marker) else {
                let keep = (1..marker.len().min(self.tail.len() + 1))
                    .rev()
                    .find(|&n| self.tail.ends_with(&marker[..n]))
                    .unwrap_or(0);
                let cut = self.tail.len() - keep;
                if self.started {
                    append(&self.tail[..cut])
                }
                self.tail.drain(..cut);
                return Ok(());
            };
            if self.started {
                append(&self.tail[..at])
            }
            self.tail.drain(..at);
            let Some(nl) = self.tail.iter().position(|&b| b == b'\n') else {
                return if self.tail.len() > marker.len() + 32 {
                    Err("closed")
                } else {
                    Ok(())
                };
            };
            if self.started {
                self.code = Some(
                    std::str::from_utf8(&self.tail[marker.len()..nl])
                        .ok()
                        .and_then(|s| s.trim().parse().ok())
                        .ok_or("closed")?,
                );
                return Ok(());
            }
            self.started = true;
            self.tail.drain(..=nl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_split_markers_and_no_newline() {
        let mut p = Parser::default();
        let mut out = Vec::new();
        for byte in b"startup\r\nBEGIN\r\naENbEND17\r\njunk" {
            p.feed(&[*byte], b"BEGIN", b"END", |s| out.extend_from_slice(s))
                .unwrap();
        }
        assert_eq!(out, b"aENb");
        assert_eq!(p.code, Some(17));
    }
}
