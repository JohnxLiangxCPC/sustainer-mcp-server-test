//! Common workstation tools. Registration never accesses the desktop or files.
mod desktop;
mod filesystem;
use mcp_registry::{RegistryError, ToolRegistry};

pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    registry.register(filesystem::ReadFile::new())
}

pub fn register_with_platform(
    registry: &mut ToolRegistry,
    platform: mcp_platform::PlatformHandle,
) -> Result<(), RegistryError> {
    register(registry)?;
    registry.register(desktop::Capture::new(platform))
}
