mod instance;
mod protocol;
#[cfg(test)]
mod tests;
mod transport;

use mcp_config::{Config, Level};
use mcp_logging::{Event, Journal, Logger, Record, Settings, Stream};
use mcp_registry::{ToolError, ToolRegistry};
use mcp_router::Router;
use rmcp::ServiceExt;
use std::{path::PathBuf, process::ExitCode, sync::Arc, time::Duration};
use uuid::Uuid;

fn level(l: Level) -> mcp_logging::Level {
    match l {
        Level::Trace => mcp_logging::Level::Trace,
        Level::Debug => mcp_logging::Level::Debug,
        Level::Info => mcp_logging::Level::Info,
        Level::Warn => mcp_logging::Level::Warn,
        Level::Error => mcp_logging::Level::Error,
    }
}

fn settings(cfg: &Config) -> Settings {
    let l = &cfg.logging;
    Settings {
        device_id: cfg.device.id.clone(),
        directory: l.directory.clone(),
        max_bytes: l.rotation.max_file_size_mb * 1_048_576,
        stderr: l.stderr,
        level: level(l.level),
        modules: l
            .modules
            .iter()
            .map(|(k, v)| (k.clone(), level(*v)))
            .collect(),
    }
}

async fn serve<R, W>(
    router: Arc<Router>,
    log: Arc<dyn Journal>,
    input: R,
    output: W,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let owner = Uuid::new_v4();
    let service = protocol::Service {
        owner,
        router: router.clone(),
    };
    let io = transport::Stdio::new(input, output, log);
    let running = service
        .serve(io)
        .await
        .map_err(|_| "MCP initialization failed")?;
    let waiting = running.waiting();
    tokio::pin!(waiting);
    let mut timer = tokio::time::interval(Duration::from_millis(100));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let done = loop {
        tokio::select! {
            result=&mut waiting=>break result,
            _=timer.tick()=>{let _=router.tick();}
        }
    };
    let _ = router.disconnect(owner);
    while router.running() {
        timer.tick().await;
        let _ = router.tick();
    }
    done.map_err(|_| "MCP transport failed")?;
    Ok(())
}

fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(args.next().unwrap_or_else(|| "config.toml".into()));
    if args.next().is_some() {
        return Err("Expected a single configuration path".into());
    }
    mcp_logging::harden_identity().map_err(|_| "Unsafe service identity")?;
    let path = std::path::absolute(path).map_err(|_| "Invalid configuration path")?;
    let text =
        mcp_logging::read_config(&path).map_err(|_| "Configuration unavailable or unprotected")?;
    let cfg = Config::parse(&text).map_err(|e| e.to_string())?;
    let _guard = instance::acquire().map_err(|_| "DEVICE_BUSY")?;
    let log = Arc::new(Logger::start(settings(&cfg)).map_err(|e| e.to_string())?);
    let result = run_configured(&cfg, &log);
    if result.is_err() {
        let _ = log.record(Stream::Error, Record::new(Event::Failure));
    }
    log.shutdown().map_err(|e| e.to_string())?;
    result
}

fn platform(backend: mcp_config::Backend) -> mcp_platform::PlatformHandle {
    use mcp_config::Backend;
    use mcp_platform::{BackendKind, PlatformHandle};
    PlatformHandle::new(match backend {
        Backend::Auto => BackendKind::Auto,
        Backend::Windows => BackendKind::Windows,
        Backend::X11 => BackendKind::X11,
        Backend::Wayland => BackendKind::Wayland,
        Backend::None => BackendKind::None,
    })
}

fn run_configured(cfg: &Config, log: &Arc<Logger>) -> Result<(), String> {
    log.record(Stream::System, Record::new(Event::Configuration))
        .map_err(|e| e.to_string())?;
    for scope in [
        std::env::current_dir().map_err(|_| "Unknown working directory")?,
        std::env::temp_dir(),
    ] {
        mcp_permission::disjoint(&scope, &cfg.logging.directory)
            .map_err(|_| "Unsafe logging scope")?;
    }
    #[cfg(windows)]
    if cfg.modules.common.enabled && cfg.platform.desktop.backend != mcp_config::Backend::None {
        for exe in &cfg.modules.common.desktop_programs {
            let error = "Invalid configuration at modules.common.desktop_programs";
            let parent = exe.parent().ok_or(error)?;
            mcp_permission::verify_program(exe, parent, &cfg.logging.directory)
                .map_err(|_| error)?;
            mcp_logging::check_installation(exe, parent).map_err(|_| error)?;
        }
    }
    let mut registry = ToolRegistry::default();
    mcp_common::register_with_platform(&mut registry, platform(cfg.platform.desktop.backend))
        .map_err(|e| e.to_string())?;
    let router = Router::new(cfg, &registry, log.clone()).map_err(|e| match e {
        ToolError::UnknownTool => "Invalid configuration at modules.common.functions",
        ToolError::AuditUnavailable => "AUDIT_UNAVAILABLE",
        _ if cfg
            .modules
            .common
            .functions
            .iter()
            .any(|f| f != "filesystem.file.read" && f != "desktop.screen.capture") =>
        {
            "Invalid configuration at modules.common"
        }
        _ => "Invalid configuration at modules.common.read_roots",
    })?;
    let runtime = tokio::runtime::Runtime::new().map_err(|_| "Runtime unavailable")?;
    runtime.block_on(async {
        let (input, output) = rmcp::transport::stdio();
        serve(Arc::new(router), log.clone(), input, output).await
    })
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| eprintln!("Internal workstation failure")));
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
