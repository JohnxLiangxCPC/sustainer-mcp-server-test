//! Native UI observations. COM interfaces and runtime IDs never cross MCP.
use crate::{DesktopCapability, PlatformError, PlatformHandle, Window, input::Rect};
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub path: Vec<usize>,
    pub runtime: Vec<i32>,
    pub role: String,
    pub name: String,
    pub automation_id: String,
    pub bounds: Option<Rect>,
    pub enabled: bool,
    pub focused: bool,
    pub protected: bool,
    pub offscreen: bool,
    pub actions: Vec<&'static str>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub toggle: Option<i32>,
    pub value: Option<f64>,
}
#[derive(Default)]
pub struct Tree {
    pub nodes: Vec<Element>,
    pub truncated: bool,
}
pub enum Request<'a> {
    Text,
    Action {
        kind: &'a str,
        text: Option<&'a str>,
        value: Option<f64>,
    },
}
impl PlatformHandle {
    pub fn ui_tree(
        &self,
        w: &Window,
        limit: usize,
        depth: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Tree, PlatformError> {
        self.require(DesktopCapability::Semantic)?;
        self.backend()?.ui_tree(w, limit, depth, stop)
    }
    pub fn ui_call(
        &self,
        w: &Window,
        e: &Element,
        req: Request<'_>,
        stop: &dyn Fn() -> bool,
    ) -> Result<String, PlatformError> {
        self.require(DesktopCapability::Semantic)?;
        self.backend()?.ui_call(w, e, req, stop)
    }
}
