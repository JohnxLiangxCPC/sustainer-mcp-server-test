//! Task snapshots are plain values. Open and release every COM object on
//! the current blocking thread, including when a provider fails mid-walk.
use super::visual;
use crate::{
    PlatformError::{
        self, Cancelled, InvalidInput, SessionUnavailable, TargetChanged, UnknownOutcome,
    },
    Window,
    input::Rect,
    ui::{Element, Request, Tree},
};
use windows::{
    Win32::{
        Foundation::HWND,
        System::{Com::*, Ole::*, Variant::VT_I4},
        UI::Accessibility::*,
    },
    core::{BSTR, Interface},
};
type Result<T> = std::result::Result<T, PlatformError>;
struct Apartment;
impl Apartment {
    fn enter() -> Result<Self> {
        // SAFETY: balance both S_OK and S_FALSE on the calling thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
            .map_err(|_| SessionUnavailable)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
fn client(_token: &Apartment) -> Result<IUIAutomation2> {
    // SAFETY: an MTA apartment is active until the returned interface is dropped.
    unsafe {
        let api: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .map_err(|_| SessionUnavailable)?;
        api.SetConnectionTimeout(2000)
            .and_then(|_| api.SetTransactionTimeout(2000))
            .map_err(|_| SessionUnavailable)?;
        Ok(api)
    }
}
fn valid(w: &Window, stop: &dyn Fn() -> bool) -> Result<()> {
    if stop() {
        return Err(Cancelled);
    }
    if visual::snapshot(w.native as _).as_ref() != Some(w) {
        return Err(TargetChanged);
    }
    Ok(())
}
fn runtime(e: &IUIAutomationElement) -> Result<Vec<i32>> {
    struct Array(*mut SAFEARRAY);
    impl Drop for Array {
        fn drop(&mut self) {
            unsafe {
                let _ = SafeArrayDestroy(self.0);
            }
        }
    }
    // SAFETY: UIA returns an owned, one-dimensional array of signed 32-bit IDs.
    // Check its type, length and element size before copying.
    unsafe {
        let ptr = e.GetRuntimeId().map_err(|_| TargetChanged)?;
        if ptr.is_null() {
            return Err(TargetChanged);
        }
        let _owner = Array(ptr);
        if SafeArrayGetDim(ptr) != 1
            || SafeArrayGetElemsize(ptr) != 4
            || SafeArrayGetVartype(ptr).ok() != Some(VT_I4)
        {
            return Err(TargetChanged);
        }
        let low = SafeArrayGetLBound(ptr, 1).map_err(|_| TargetChanged)?;
        let high = SafeArrayGetUBound(ptr, 1).map_err(|_| TargetChanged)?;
        if !matches!(high.checked_sub(low), Some(0..=63)) {
            return Err(TargetChanged);
        }
        (low..=high)
            .map(|idx| {
                let mut value = 0i32;
                SafeArrayGetElement(ptr, &idx, (&mut value as *mut i32).cast())
                    .map_err(|_| TargetChanged)?;
                Ok(value)
            })
            .collect()
    }
}
fn pattern<T: Interface>(e: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Option<T> {
    unsafe { e.GetCurrentPatternAs(id).ok() }
}
fn role(code: i32) -> String {
    let roles = [
        "button",
        "calendar",
        "checkbox",
        "combobox",
        "edit",
        "hyperlink",
        "image",
        "listitem",
        "list",
        "menu",
        "menubar",
        "menuitem",
        "progressbar",
        "radiobutton",
        "scrollbar",
        "slider",
        "spinner",
        "statusbar",
        "tab",
        "tabitem",
        "text",
        "toolbar",
        "tooltip",
        "tree",
        "treeitem",
        "custom",
        "group",
        "thumb",
        "datagrid",
        "dataitem",
        "document",
        "splitbutton",
        "window",
        "pane",
        "header",
        "headeritem",
        "table",
        "titlebar",
        "separator",
        "semanticzoom",
        "appbar",
    ];
    roles
        .get(code.saturating_sub(50000) as usize)
        .copied()
        .unwrap_or("unknown")
        .into()
}
fn short(b: windows::core::Result<BSTR>) -> String {
    b.map(|s| s.to_string().chars().take(256).collect())
        .unwrap_or_default()
}
fn inspect(e: &IUIAutomationElement, path: Vec<usize>, pid: u32) -> Result<Element> {
    // SAFETY: all access happens in the owning apartment. Treat unavailable
    // password metadata as protected. Never fetch such names, values or children.
    unsafe {
        if e.CurrentProcessId().ok().map(|p| p as u32) != Some(pid) {
            return Err(TargetChanged);
        }
        let protected = e.CurrentIsPassword().ok().is_none_or(|b| b.as_bool());
        let mut node = Element {
            path,
            runtime: runtime(e)?,
            role: role(e.CurrentControlType().map_err(|_| TargetChanged)?.0),
            name: String::new(),
            automation_id: String::new(),
            bounds: e.CurrentBoundingRectangle().ok().and_then(|r| {
                Some(Rect {
                    x: r.left,
                    y: r.top,
                    width: r.right.checked_sub(r.left)?,
                    height: r.bottom.checked_sub(r.top)?,
                })
            }),
            enabled: e.CurrentIsEnabled().is_ok_and(|b| b.as_bool()),
            focused: e.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool()),
            protected,
            offscreen: e.CurrentIsOffscreen().ok().is_none_or(|b| b.as_bool()),
            actions: vec![],
            selected: None,
            expanded: None,
            toggle: None,
            value: None,
        };
        if protected {
            return Ok(node);
        }
        node.name = short(e.CurrentName());
        node.automation_id = short(e.CurrentAutomationId());
        if e.CurrentIsKeyboardFocusable().is_ok_and(|b| b.as_bool()) {
            node.actions.push("focus")
        }
        if pattern::<IUIAutomationInvokePattern>(e, UIA_InvokePatternId).is_some() {
            node.actions.push("invoke")
        }
        if let Some(p) = pattern::<IUIAutomationTogglePattern>(e, UIA_TogglePatternId) {
            node.toggle = p.CurrentToggleState().ok().map(|s| s.0);
            node.actions.push("toggle")
        }
        if let Some(p) = pattern::<IUIAutomationSelectionItemPattern>(e, UIA_SelectionItemPatternId)
        {
            node.selected = p.CurrentIsSelected().ok().map(|s| s.as_bool());
            node.actions.push("select")
        }
        if let Some(p) =
            pattern::<IUIAutomationExpandCollapsePattern>(e, UIA_ExpandCollapsePatternId)
            && let Ok(s) = p.CurrentExpandCollapseState()
            && s != ExpandCollapseState_LeafNode
        {
            node.expanded = Some(s == ExpandCollapseState_Expanded);
            node.actions.extend(["expand", "collapse"])
        }
        if let Some(p) = pattern::<IUIAutomationValuePattern>(e, UIA_ValuePatternId)
            && p.CurrentIsReadOnly().is_ok_and(|b| !b.as_bool())
        {
            node.actions.push("set_text")
        }
        if let Some(p) = pattern::<IUIAutomationRangeValuePattern>(e, UIA_RangeValuePatternId) {
            node.value = p.CurrentValue().ok().filter(|v| v.is_finite());
            if p.CurrentIsReadOnly().is_ok_and(|b| !b.as_bool()) {
                node.actions.push("set_value");
                if p.CurrentSmallChange()
                    .is_ok_and(|v| v.is_finite() && v > 0.0)
                {
                    node.actions.extend(["increment", "decrement"])
                }
            }
        }
        if let Some(p) = pattern::<IUIAutomationScrollPattern>(e, UIA_ScrollPatternId) {
            if p.CurrentVerticallyScrollable().is_ok_and(|b| b.as_bool()) {
                node.actions.extend(["scroll_up", "scroll_down"])
            }
            if p.CurrentHorizontallyScrollable().is_ok_and(|b| b.as_bool()) {
                node.actions.extend(["scroll_left", "scroll_right"])
            }
        }
        if !node.enabled || node.offscreen {
            node.actions.clear()
        }
        Ok(node)
    }
}
fn root(api: &IUIAutomation2, w: &Window) -> Result<IUIAutomationElement> {
    unsafe { api.ElementFromHandle(HWND(w.native as _)) }.map_err(|_| TargetChanged)
}
pub(super) fn tree(
    w: &Window,
    limit: usize,
    depth: usize,
    stop: &dyn Fn() -> bool,
) -> Result<Tree> {
    let _dpi = visual::Dpi::enter()?;
    valid(w, stop)?;
    let token = Apartment::enter()?;
    let api = client(&token)?;
    let walker = unsafe { api.ControlViewWalker() }.map_err(|_| SessionUnavailable)?;
    let mut pending = std::collections::VecDeque::from([(root(&api, w)?, vec![])]);
    let mut tree = Tree::default();
    let mut visited = 1;
    while let Some((el, path)) = pending.pop_front() {
        if stop() {
            return Err(Cancelled);
        }
        let node = match inspect(&el, path.clone(), w.pid) {
            Ok(n) => n,
            Err(_) if !path.is_empty() => {
                tree.truncated = true;
                continue;
            }
            Err(err) => return Err(err),
        };
        let descend = !node.protected;
        tree.nodes.push(node);
        if !descend {
            continue;
        }
        let mut child = unsafe { walker.GetFirstChildElement(&el) };
        let mut index = 0;
        while let Ok(next) = child {
            if stop() {
                return Err(Cancelled);
            }
            if path.len() >= depth || visited >= limit {
                tree.truncated = true;
                break;
            }
            let mut target = path.clone();
            target.push(index);
            child = unsafe { walker.GetNextSiblingElement(&next) };
            pending.push_back((next, target));
            visited += 1;
            index += 1;
        }
    }
    valid(w, stop)?;
    Ok(tree)
}
pub(super) fn call(
    w: &Window,
    saved: &Element,
    req: Request<'_>,
    stop: &dyn Fn() -> bool,
) -> Result<String> {
    let _dpi = visual::Dpi::enter()?;
    valid(w, stop)?;
    let token = Apartment::enter()?;
    let api = client(&token)?;
    let walker = unsafe { api.ControlViewWalker() }.map_err(|_| SessionUnavailable)?;
    let mut el = root(&api, w)?;
    // SAFETY: descend only through this root. Never resolve a caller-provided
    // HWND, runtime ID, process ID or point as an accessibility target.
    unsafe {
        for &index in &saved.path {
            if stop() {
                return Err(Cancelled);
            }
            if el.CurrentProcessId().ok().map(|p| p as u32) != Some(w.pid)
                || el.CurrentIsPassword().ok().is_none_or(|p| p.as_bool())
            {
                return Err(TargetChanged);
            }
            el = walker
                .GetFirstChildElement(&el)
                .map_err(|_| TargetChanged)?;
            for _ in 0..index {
                el = walker
                    .GetNextSiblingElement(&el)
                    .map_err(|_| TargetChanged)?
            }
        }
        let now = inspect(&el, saved.path.clone(), w.pid)?;
        if now != *saved || now.protected {
            return Err(TargetChanged);
        }
        valid(w, stop)?;
        let Request::Action { kind, text, value } = req else {
            let s = if let Some(p) = pattern::<IUIAutomationTextPattern>(&el, UIA_TextPatternId) {
                p.DocumentRange().and_then(|r| r.GetText(65536))
            } else {
                pattern::<IUIAutomationValuePattern>(&el, UIA_ValuePatternId)
                    .ok_or(InvalidInput)?
                    .CurrentValue()
            };
            return Ok(s
                .map_err(|_| TargetChanged)?
                .to_string()
                .chars()
                .take(65536)
                .collect());
        };
        if !w.focused || !now.actions.contains(&kind) {
            return Err(TargetChanged);
        }
        macro_rules! get {
            ($ty:ty,$id:expr) => {
                pattern::<$ty>(&el, $id).ok_or(TargetChanged)?
            };
        }
        let result = match kind {
            "focus" => el.SetFocus(),
            "invoke" => get!(IUIAutomationInvokePattern, UIA_InvokePatternId).Invoke(),
            "toggle" => get!(IUIAutomationTogglePattern, UIA_TogglePatternId).Toggle(),
            "select" => get!(
                IUIAutomationSelectionItemPattern,
                UIA_SelectionItemPatternId
            )
            .Select(),
            "expand" => get!(
                IUIAutomationExpandCollapsePattern,
                UIA_ExpandCollapsePatternId
            )
            .Expand(),
            "collapse" => get!(
                IUIAutomationExpandCollapsePattern,
                UIA_ExpandCollapsePatternId
            )
            .Collapse(),
            "set_text" => get!(IUIAutomationValuePattern, UIA_ValuePatternId)
                .SetValue(&BSTR::from(text.ok_or(InvalidInput)?)),
            "set_value" | "increment" | "decrement" => {
                let p = get!(IUIAutomationRangeValuePattern, UIA_RangeValuePatternId);
                let v = if kind == "set_value" {
                    value.ok_or(InvalidInput)?
                } else {
                    let step = p.CurrentSmallChange().map_err(|_| TargetChanged)?;
                    now.value.ok_or(InvalidInput)? + if kind == "increment" { step } else { -step }
                };
                if !v.is_finite()
                    || v < p.CurrentMinimum().map_err(|_| TargetChanged)?
                    || v > p.CurrentMaximum().map_err(|_| TargetChanged)?
                {
                    return Err(InvalidInput);
                }
                p.SetValue(v)
            }
            "scroll_up" | "scroll_down" | "scroll_left" | "scroll_right" => {
                let delta = if matches!(kind, "scroll_up" | "scroll_left") {
                    ScrollAmount_SmallDecrement
                } else {
                    ScrollAmount_SmallIncrement
                };
                let (x, y) = if matches!(kind, "scroll_left" | "scroll_right") {
                    (delta, ScrollAmount_NoAmount)
                } else {
                    (ScrollAmount_NoAmount, delta)
                };
                get!(IUIAutomationScrollPattern, UIA_ScrollPatternId).Scroll(x, y)
            }
            _ => return Err(InvalidInput),
        };
        result.map_err(|_| UnknownOutcome)?;
        Ok(String::new())
    }
}
