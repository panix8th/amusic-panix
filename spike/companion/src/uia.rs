//! UI Automation reader for the Apple Music window: the fallback when SMTC
//! does not expose something. Read-only, except an optional Invoke test.

use std::time::Instant;

use spike_common::{Context, Res};
use windows::Win32::{
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationRangeValuePattern,
        IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_ExpandCollapsePatternId,
        UIA_InvokePatternId, UIA_RangeValuePatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
        UIA_ValuePatternId,
    },
};

#[derive(Debug, Clone)]
pub struct Node {
    pub depth: usize,
    pub window: usize,
    pub control_type: &'static str,
    pub name: String,
    pub automation_id: String,
    pub class_name: String,
    pub framework: String,
    pub enabled: bool,
    pub invoke: bool,
    pub toggle: Option<i32>,
    pub range: Option<(f64, f64)>,
    pub value: Option<String>,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub size: (i32, i32),
}

pub struct Dump {
    pub windows: Vec<String>,
    pub nodes: Vec<Node>,
    pub ms: u64,
    pub truncated: bool,
    automation: IUIAutomation,
    elements: Vec<IUIAutomationElement>,
}

impl Dump {
    /// Invoke the element behind `nodes[index]` (Invoke pattern).
    pub fn invoke(&self, index: usize) -> Res<()> {
        let el = self.elements.get(index).ctx("node index")?;
        let pattern: IUIAutomationInvokePattern =
            unsafe { el.GetCurrentPatternAs(UIA_InvokePatternId) }.ctx("Invoke pattern")?;
        unsafe { pattern.Invoke() }.ctx("Invoke")
    }

    #[allow(dead_code)]
    pub fn automation(&self) -> &IUIAutomation {
        &self.automation
    }
}

pub fn control_type_name(id: i32) -> &'static str {
    match id {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        50039 => "SemanticZoom",
        50040 => "AppBar",
        _ => "Other",
    }
}

fn describe(el: &IUIAutomationElement, depth: usize, window: usize) -> Node {
    unsafe {
        let s = |r: windows::core::Result<windows::core::BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
        let rect = el.CurrentBoundingRectangle().unwrap_or_default();
        let toggle = el
            .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            .ok()
            .and_then(|p| p.CurrentToggleState().ok())
            .map(|t| t.0);
        let range = el
            .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
            .ok()
            .and_then(|p| Some((p.CurrentValue().ok()?, p.CurrentMaximum().ok()?)));
        let value = el
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .and_then(|p| p.CurrentValue().ok())
            .map(|b| b.to_string())
            .filter(|v| !v.is_empty());
        Node {
            depth,
            window,
            control_type: control_type_name(el.CurrentControlType().map(|c| c.0).unwrap_or(0)),
            name: s(el.CurrentName()),
            automation_id: s(el.CurrentAutomationId()),
            class_name: s(el.CurrentClassName()),
            framework: s(el.CurrentFrameworkId()),
            enabled: el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
            invoke: el.GetCurrentPattern(UIA_InvokePatternId).is_ok(),
            toggle,
            range,
            value,
            selection_item: el.GetCurrentPattern(UIA_SelectionItemPatternId).is_ok(),
            expand_collapse: el.GetCurrentPattern(UIA_ExpandCollapsePatternId).is_ok(),
            size: (rect.right - rect.left, rect.bottom - rect.top),
        }
    }
}

struct Walk<'a> {
    walker: &'a IUIAutomationTreeWalker,
    max_depth: usize,
    max_nodes: usize,
    nodes: Vec<Node>,
    elements: Vec<IUIAutomationElement>,
    truncated: bool,
}

impl Walk<'_> {
    fn visit(&mut self, el: &IUIAutomationElement, depth: usize, window: usize) {
        if self.nodes.len() >= self.max_nodes {
            self.truncated = true;
            return;
        }
        self.nodes.push(describe(el, depth, window));
        self.elements.push(el.clone());
        if depth >= self.max_depth {
            return;
        }
        let mut child = unsafe { self.walker.GetFirstChildElement(el) }.ok();
        while let Some(c) = child {
            self.visit(&c, depth + 1, window);
            if self.nodes.len() >= self.max_nodes {
                self.truncated = true;
                return;
            }
            child = unsafe { self.walker.GetNextSiblingElement(&c) }.ok();
        }
    }
}

/// Dump the control-view tree of every top-level window owned by `pids`.
/// Needs COM initialised on this thread (the spike uses the MTA).
pub fn dump(pids: &[u32], max_depth: usize, max_nodes: usize) -> Res<Dump> {
    let t = Instant::now();
    let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
        .ctx("CoCreateInstance(CUIAutomation)")?;
    let root = unsafe { automation.GetRootElement() }.ctx("GetRootElement")?;
    let walker = unsafe { automation.ControlViewWalker() }.ctx("ControlViewWalker")?;
    let mut top = Vec::new();
    let mut child = unsafe { walker.GetFirstChildElement(&root) }.ok();
    while let Some(el) = child {
        let pid = unsafe { el.CurrentProcessId() }.unwrap_or(0) as u32;
        if pids.contains(&pid) {
            top.push(el.clone());
        }
        child = unsafe { walker.GetNextSiblingElement(&el) }.ok();
    }
    let mut walk =
        Walk { walker: &walker, max_depth, max_nodes, nodes: Vec::new(), elements: Vec::new(), truncated: false };
    let mut windows = Vec::new();
    for (i, w) in top.iter().enumerate() {
        let class = unsafe { w.CurrentClassName() }.map(|b| b.to_string()).unwrap_or_default();
        let framework = unsafe { w.CurrentFrameworkId() }.map(|b| b.to_string()).unwrap_or_default();
        windows.push(format!("{class} ({framework})"));
        walk.visit(w, 0, i);
    }
    Ok(Dump {
        windows,
        nodes: walk.nodes,
        ms: t.elapsed().as_millis() as u64,
        truncated: walk.truncated,
        automation,
        elements: walk.elements,
    })
}
