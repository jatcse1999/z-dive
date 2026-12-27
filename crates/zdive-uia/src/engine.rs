use crate::chromium::wake_chromium_accessibility;
use crate::types::{BrowserTab, Rect, UiAction, UiNode, UiSnapshot, WindowInfo};
use anyhow::{anyhow, Context, Result};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use windows::core::{BSTR, Interface, PWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, IUIAutomation,
    IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern, IUIAutomationScrollPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount,
    ToggleState_On, TreeScope_Children, TreeScope_Element, TreeScope_Subtree,
    UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_ExpandCollapsePatternId,
    UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId, UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsScrollPatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId, UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId, UIA_LegacyIAccessiblePatternId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
    UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_ScrollPatternId, UIA_SelectionItemIsSelectedPropertyId,
    UIA_SelectionItemPatternId, UIA_SliderControlTypeId, UIA_SplitButtonControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ToolBarControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, IsZoomed, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_GETTEXT,
};

#[derive(Debug, Clone)]
pub struct UiaActionResult {
    pub used_pattern: bool,
    pub message: String,
    pub center: Option<(i32, i32)>,
}

enum UiaCommand {
    ReadTextRows {
        element_id: String,
        reply: oneshot::Sender<Result<Vec<String>>>,
    },
    QueryFocused {
        reply: oneshot::Sender<Result<Option<UiNode>>>,
    },
    QueryControls {
        hwnd: isize,
        roles: Vec<String>,
        name_hint: Option<String>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<UiNode>>>,
    },
    QueryRegion {
        hwnd: isize,
        region: Rect,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<UiNode>>>,
    },
    ExpandSubtree {
        element_id: String,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<UiNode>>>,
    },
    SnapshotForeground {
        observe_only: bool,
        max_nodes: usize,
        reply: oneshot::Sender<Result<UiSnapshot>>,
    },
    SnapshotWindow {
        hwnd: isize,
        max_nodes: usize,
        reply: oneshot::Sender<Result<UiSnapshot>>,
    },
    ListWindows {
        reply: oneshot::Sender<Result<Vec<WindowInfo>>>,
    },
    ListBrowserTabs {
        hwnd: isize,
        reply: oneshot::Sender<Result<Vec<BrowserTab>>>,
    },
    ActivateBrowserTab {
        hwnd: isize,
        queries: Vec<String>,
        reply: oneshot::Sender<Result<Option<BrowserTab>>>,
    },
    Invoke {
        element_id: String,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
    SetValue {
        element_id: String,
        value: String,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
    Toggle {
        element_id: String,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
    Select {
        element_id: String,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
    Expand {
        element_id: String,
        expand: bool,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
    Focus {
        element_id: String,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
    Scroll {
        element_id: String,
        direction: String,
        reply: oneshot::Sender<Result<UiaActionResult>>,
    },
}

/// Thread-safe handle to a dedicated COM MTA Windows UI Automation worker.
#[derive(Clone)]
pub struct UiaEngine {
    tx: mpsc::Sender<UiaCommand>,
}

impl UiaEngine {
    pub fn start() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<UiaCommand>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();

        std::thread::Builder::new()
            .name("zdive-uia-worker".into())
            .spawn(move || {
                unsafe {
                    let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                    if hr.is_err() {
                        let _ = ready_tx.send(Err(anyhow!("CoInitializeEx failed: {:?}", hr)));
                        return;
                    }
                }

                let init_res = (|| -> Result<(IUIAutomation, IUIAutomationCacheRequest)> {
                    let automation: IUIAutomation = unsafe {
                        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                            .context("CoCreateInstance(CUIAutomation) failed")?
                    };
                    let cache_req = build_cache_request(&automation)?;
                    Ok((automation, cache_req))
                })();

                let (automation, cache_req) = match init_res {
                    Ok(v) => {
                        let _ = ready_tx.send(Ok(()));
                        v
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        unsafe { CoUninitialize() };
                        return;
                    }
                };

                let mut element_cache: HashMap<String, (IUIAutomationElement, Rect)> = HashMap::new();
                let mut woken_hwnds: HashSet<isize> = HashSet::new();

                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        UiaCommand::ReadTextRows { element_id, reply } => {
                            let result = (|| -> Result<Vec<String>> {
                                let (root, _) = element_cache.get(&element_id)
                                    .ok_or_else(|| anyhow!("Text container is no longer available"))?;
                                unsafe {
                                    let cond = automation.CreatePropertyCondition(
                                        UIA_ControlTypePropertyId,
                                        &windows::core::VARIANT::from(UIA_TextControlTypeId.0),
                                    )?;
                                    let rows = root.FindAllBuildCache(TreeScope_Subtree, &cond, &cache_req)?;
                                    let mut names = Vec::new();
                                    for i in 0..rows.Length()?.min(640) {
                                        let name = rows.GetElement(i)?.CachedName()?.to_string();
                                        if !name.is_empty() && name.len() <= 96 {
                                            names.push(name);
                                        }
                                    }
                                    Ok(names)
                                }
                            })();
                            let _ = reply.send(result);
                        }
                        UiaCommand::QueryFocused { reply } => {
                            let res = query_focused_element(&automation, &cache_req, &mut element_cache);
                            let _ = reply.send(res);
                        }
                        UiaCommand::QueryControls {
                            hwnd,
                            roles,
                            name_hint,
                            limit,
                            reply,
                        } => {
                            let h = if hwnd == 0 {
                                unsafe { GetForegroundWindow() }
                            } else {
                                HWND(hwnd as *mut core::ffi::c_void)
                            };
                            let res = query_controls_targeted(
                                &automation,
                                &cache_req,
                                h,
                                &roles,
                                name_hint.as_deref(),
                                limit,
                                &mut element_cache,
                            );
                            let _ = reply.send(res);
                        }
                        UiaCommand::QueryRegion {
                            hwnd,
                            region,
                            limit,
                            reply,
                        } => {
                            let h = if hwnd == 0 {
                                unsafe { GetForegroundWindow() }
                            } else {
                                HWND(hwnd as *mut core::ffi::c_void)
                            };
                            let res = query_region_elements(
                                &automation,
                                &cache_req,
                                h,
                                region,
                                limit,
                                &mut element_cache,
                            );
                            let _ = reply.send(res);
                        }
                        UiaCommand::ExpandSubtree {
                            element_id,
                            limit,
                            reply,
                        } => {
                            let res = expand_element_subtree(
                                &automation,
                                &cache_req,
                                &element_id,
                                limit,
                                &mut element_cache,
                            );
                            let _ = reply.send(res);
                        }
                        UiaCommand::SnapshotForeground { observe_only, max_nodes, reply } => {
                            let hwnd = unsafe { GetForegroundWindow() };
                            let mut scratch = HashMap::new();
                            let res = capture_window_snapshot(
                                &automation,
                                &cache_req,
                                hwnd,
                                max_nodes,
                                if observe_only { &mut scratch } else { &mut element_cache },
                                &mut woken_hwnds,
                            );
                            let _ = reply.send(res);
                        }
                        UiaCommand::SnapshotWindow {
                            hwnd,
                            max_nodes,
                            reply,
                        } => {
                            let h = HWND(hwnd as *mut core::ffi::c_void);
                            let res = capture_window_snapshot(
                                &automation,
                                &cache_req,
                                h,
                                max_nodes,
                                &mut element_cache,
                                &mut woken_hwnds,
                            );
                            let _ = reply.send(res);
                        }
                        UiaCommand::ListWindows { reply } => {
                            let _ = reply.send(Ok(enumerate_visible_windows()));
                        }
                        UiaCommand::ListBrowserTabs { hwnd, reply } => {
                            let h = HWND(hwnd as *mut core::ffi::c_void);
                            let win = window_info_from_hwnd(h, false);
                            let res = collect_browser_tab_elements(
                                &automation,
                                &cache_req,
                                h,
                                &win.process_name,
                            )
                            .map(|items| items.into_iter().map(|(tab, _, _)| tab).collect());
                            let _ = reply.send(res);
                        }
                        UiaCommand::ActivateBrowserTab {
                            hwnd,
                            queries,
                            reply,
                        } => {
                            let h = HWND(hwnd as *mut core::ffi::c_void);
                            let win = window_info_from_hwnd(h, false);
                            let res = activate_browser_tab_for_hwnd(
                                &automation,
                                &cache_req,
                                h,
                                &win.process_name,
                                &queries,
                            );
                            let _ = reply.send(res);
                        }
                        UiaCommand::Invoke { element_id, reply } => {
                            let res = exec_invoke(&element_cache, &element_id);
                            let _ = reply.send(res);
                        }
                        UiaCommand::SetValue {
                            element_id,
                            value,
                            reply,
                        } => {
                            let res = exec_set_value(&element_cache, &element_id, &value);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Toggle { element_id, reply } => {
                            let res = exec_toggle(&element_cache, &element_id);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Select { element_id, reply } => {
                            let res = exec_select(&element_cache, &element_id);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Expand {
                            element_id,
                            expand,
                            reply,
                        } => {
                            let res = exec_expand(&element_cache, &element_id, expand);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Focus { element_id, reply } => {
                            let res = exec_focus(&element_cache, &element_id);
                            let _ = reply.send(res);
                        }
                        UiaCommand::Scroll {
                            element_id,
                            direction,
                            reply,
                        } => {
                            let res = exec_scroll(&element_cache, &element_id, &direction);
                            let _ = reply.send(res);
                        }
                    }
                }

                drop(element_cache);
                drop(cache_req);
                drop(automation);
                unsafe { CoUninitialize() };
            })?;

        ready_rx
            .recv()
            .map_err(|_| anyhow!("UIA worker failed during startup"))??;

        Ok(Self { tx })
    }

    async fn await_reply<T>(
        rx: oneshot::Receiver<Result<T>>,
        op: &str,
        limit: Duration,
    ) -> Result<T> {
        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("UIA {op} cancelled")),
            Err(_) => Err(anyhow!("UIA {op} timed out after {}ms", limit.as_millis())),
        }
    }

    /// Read short text rows including scrolled history without exposing offscreen click targets.
    pub async fn read_text_rows(&self, element_id: String) -> Result<Vec<String>> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(UiaCommand::ReadTextRows { element_id, reply })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "read_text_rows", Duration::from_millis(2500)).await
    }

    /// Instant O(1) query for the currently keyboard-focused control across Windows.
    pub async fn query_focused(&self) -> Result<Option<UiNode>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::QueryFocused { reply })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "query_focused", Duration::from_millis(1200)).await
    }

    /// Targeted native C++ UIA role query (e.g. `["edit", "combo", "btn"]` + optional name hint).
    /// Finds message composers, dialogs, and primary buttons even when a huge list sidebar
    /// exceeds the default snapshot budget.
    pub async fn query_controls(
        &self,
        hwnd: isize,
        roles: Vec<String>,
        name_hint: Option<String>,
        limit: usize,
    ) -> Result<Vec<UiNode>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::QueryControls {
                hwnd,
                roles,
                name_hint,
                limit,
                reply,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "query_controls", Duration::from_millis(2500)).await
    }

    /// Spatial UIA query returning visible controls intersecting `region`, sorted smallest-area
    /// first so Dive Lens resolves the exact button/control under a user's circle or point.
    pub async fn query_region(
        &self,
        hwnd: isize,
        region: Rect,
        limit: usize,
    ) -> Result<Vec<UiNode>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::QueryRegion {
                hwnd,
                region,
                limit,
                reply,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "query_region", Duration::from_millis(2500)).await
    }

    /// Expands direct/descendant controls under an ambiguous element before falling back to a screenshot.
    pub async fn expand_subtree(&self, element_id: &str, limit: usize) -> Result<Vec<UiNode>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::ExpandSubtree {
                element_id: element_id.to_string(),
                limit,
                reply,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "expand_subtree", Duration::from_millis(2000)).await
    }

    pub async fn snapshot_foreground(&self, max_nodes: usize) -> Result<UiSnapshot> {
        self.capture_foreground(max_nodes, false).await
    }

    // Watcher snapshots must never replace the agent's ID -> element bindings.
    pub(crate) async fn capture_foreground(&self, max_nodes: usize, observe_only: bool) -> Result<UiSnapshot> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::SnapshotForeground {
                observe_only,
                max_nodes,
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "snapshot_foreground", Duration::from_millis(4500)).await
    }

    pub async fn snapshot_window(&self, hwnd: isize, max_nodes: usize) -> Result<UiSnapshot> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::SnapshotWindow {
                hwnd,
                max_nodes,
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "snapshot_window", Duration::from_millis(4500)).await
    }

    pub async fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::ListWindows { reply: tx })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "list_windows", Duration::from_millis(3000)).await
    }

    pub async fn list_browser_tabs(&self, hwnd: isize) -> Result<Vec<BrowserTab>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::ListBrowserTabs { hwnd, reply: tx })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "list_browser_tabs", Duration::from_millis(2500)).await
    }

    pub async fn activate_browser_tab(
        &self,
        hwnd: isize,
        queries: Vec<String>,
    ) -> Result<Option<BrowserTab>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::ActivateBrowserTab {
                hwnd,
                queries,
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "activate_browser_tab", Duration::from_millis(2500)).await
    }

    pub async fn invoke(&self, element_id: &str) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::Invoke {
                element_id: element_id.to_string(),
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "invoke", Duration::from_millis(2500)).await
    }

    pub async fn set_value(&self, element_id: &str, value: &str) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::SetValue {
                element_id: element_id.to_string(),
                value: value.to_string(),
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "set_value", Duration::from_millis(2500)).await
    }

    pub async fn toggle(&self, element_id: &str) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::Toggle {
                element_id: element_id.to_string(),
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "toggle", Duration::from_millis(2500)).await
    }

    pub async fn select(&self, element_id: &str) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::Select {
                element_id: element_id.to_string(),
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "select", Duration::from_millis(2500)).await
    }

    pub async fn expand(&self, element_id: &str, expand: bool) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::Expand {
                element_id: element_id.to_string(),
                expand,
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "expand", Duration::from_millis(2500)).await
    }

    pub async fn focus(&self, element_id: &str) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::Focus {
                element_id: element_id.to_string(),
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "focus", Duration::from_millis(2500)).await
    }

    pub async fn scroll(&self, element_id: &str, direction: &str) -> Result<UiaActionResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(UiaCommand::Scroll {
                element_id: element_id.to_string(),
                direction: direction.to_string(),
                reply: tx,
            })
            .map_err(|_| anyhow!("UIA worker disconnected"))?;
        Self::await_reply(rx, "scroll", Duration::from_millis(2500)).await
    }
}

fn build_cache_request(automation: &IUIAutomation) -> Result<IUIAutomationCacheRequest> {
    unsafe {
        let req = automation.CreateCacheRequest()?;
        req.SetTreeScope(TreeScope_Element)?;
        for prop in [
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_ValueValuePropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            UIA_IsInvokePatternAvailablePropertyId,
            UIA_IsValuePatternAvailablePropertyId,
            UIA_IsTogglePatternAvailablePropertyId,
            UIA_IsSelectionItemPatternAvailablePropertyId,
            UIA_IsExpandCollapsePatternAvailablePropertyId,
            UIA_IsScrollPatternAvailablePropertyId,
        ] {
            let _ = req.AddProperty(prop);
        }
        Ok(req)
    }
}

fn capture_window_snapshot(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    max_nodes: usize,
    element_cache: &mut HashMap<String, (IUIAutomationElement, Rect)>,
    woken_hwnds: &mut HashSet<isize>,
) -> Result<UiSnapshot> {
    let start = Instant::now();
    let open_windows = enumerate_visible_windows();
    let win_info = window_info_from_hwnd(hwnd, true);

    if hwnd.0.is_null() {
        return Ok(UiSnapshot {
            window: win_info,
            open_windows,
            browser_tabs: Vec::new(),
            nodes: Vec::new(),
            captured_ms: start.elapsed().as_millis() as u64,
            is_sparse: true,
        });
    }

    // 0-UIA OpenGL/Vulkan/DirectX 3D viewport apps (Blender, Unity, Godot, Unreal) have no useful
    // UIA subtree and can block `FindAllBuildCache` for 4500ms+ while rendering — return instantly (~2ms)!
    if is_zero_uia_gpu_process(&win_info.process_name) {
        return Ok(UiSnapshot {
            window: win_info,
            open_windows,
            browser_tabs: Vec::new(),
            nodes: Vec::new(),
            captured_ms: start.elapsed().as_millis() as u64,
            is_sparse: true,
        });
    }

    // Wake Chromium / Electron / WebView2 renderer accessibility ONCE per HWND (saves round-trips!)
    let hwnd_key = hwnd.0 as isize;
    if woken_hwnds.insert(hwnd_key) {
        wake_chromium_accessibility(hwnd, &win_info.class_name, &win_info.process_name);
        if woken_hwnds.len() > 64 {
            woken_hwnds.clear();
            woken_hwnds.insert(hwnd_key);
        }
    }

    let root = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, cache_req)
            .or_else(|_| automation.ElementFromHandle(hwnd))
            .context("ElementFromHandle failed")?
    };

    // Filter out offscreen elements in native C++ UIA BEFORE marshaling properties across COM!
    let cond = unsafe {
        automation
            .CreatePropertyCondition(
                UIA_IsOffscreenPropertyId,
                &windows::core::VARIANT::from(false),
            )
            .or_else(|_| automation.CreateTrueCondition())?
    };
    let all_elements = unsafe { root.FindAllBuildCache(TreeScope_Subtree, &cond, cache_req) };

    let mut nodes: Vec<UiNode> = Vec::new();
    element_cache.clear();

    let mut idx = 1usize;
    let mut hit_scan_cap = false;

    if let Ok(arr) = all_elements {
        let raw_len = unsafe { arr.Length().unwrap_or(0) };
        hit_scan_cap = raw_len >= 2400;
        let len = raw_len.min(2400);
        let mut item_count = 0usize;
        let mut repeated_btn_names: HashMap<String, usize> = HashMap::new();
        let mut repeated_text_names: HashMap<(String, (i32, i32)), usize> = HashMap::new();
        let max_list_items = (max_nodes / 5).max(12);
        let reserve_for_compose = (max_nodes / 5).clamp(12, 18);
        let reserve_for_controls = (max_nodes / 4).min(24);
        let general_cap = max_nodes.saturating_sub(reserve_for_controls + reserve_for_compose);
        let control_cap = max_nodes.saturating_sub(reserve_for_compose);

        for i in 0..len {
            if nodes.len() >= max_nodes {
                break;
            }
            let Ok(elem) = (unsafe { arr.GetElement(i) }) else {
                continue;
            };
            if let Some((node, rect)) = extract_node(&elem, idx, &win_info.rect) {
                let is_compose_or_primary = node.has_focus
                    || matches!(node.role.as_str(), "edit" | "combo" | "doc")
                    || (node.role == "btn" && is_primary_action_name(&node.name));
                let is_high_priority = is_compose_or_primary
                    || matches!(node.role.as_str(), "btn" | "chk" | "rad" | "slider");

                // Reserve the final slots strictly for focused/compose/Send/Submit controls so a huge
                // sidebar or conversation history NEVER crowds out the bottom input bar or Send button!
                if nodes.len() >= control_cap && !is_compose_or_primary {
                    continue;
                }
                if nodes.len() >= general_cap && !is_high_priority {
                    continue;
                }

                // Drop completely unnamed non-focused chrome buttons (e.g. YouTube `btn ""`) unless
                // they carry an automation_id or value!
                if node.role == "btn"
                    && !node.has_focus
                    && node.name.is_empty()
                    && node.automation_id.is_empty()
                    && node.value.is_none()
                {
                    continue;
                }

                // Deduplicate co-located duplicate web links/buttons/tabs at the exact same pixel
                // (e.g. YouTube renders every sidebar link twice at the identical `(x, y)`!).
                if matches!(node.role.as_str(), "link" | "btn" | "tab" | "menu")
                    && !node.has_focus
                    && !node.name.is_empty()
                {
                    let (cx, cy) = rect.center();
                    let is_colocated_dup = nodes.iter().rev().take(8).any(|prev| {
                        prev.role == node.role
                            && prev.name == node.name
                            && (prev.rect.center().0 - cx).abs() <= 8
                            && (prev.rect.center().1 - cy).abs() <= 8
                    });
                    if is_colocated_dup {
                        continue;
                    }
                }

                // Cap repetitive identical chrome buttons ("Snooze thread" x 7, "Settle thread" x 7,
                // "Action menu" x 8, "Not starred" x 10) so they never exhaust the UIA node budget!
                if node.role == "btn" && !node.has_focus && !node.name.is_empty() && !is_primary_action_name(&node.name) {
                    let count = repeated_btn_names.entry(node.name.clone()).or_insert(0);
                    *count += 1;
                    if *count > 2 {
                        continue;
                    }
                }

                // Cap repetitive list/grid `item` rows so sidebars leave room for the active conversation/page
                if node.role == "item" && !node.has_focus {
                    if node.name.is_empty() || item_count >= max_list_items {
                        continue;
                    }
                    // Deduplicate WhatsApp/Web stacked duplicate items sharing the same name within 28px
                    let (cx, cy) = rect.center();
                    let is_dup_item = nodes.iter().rev().take(6).any(|prev| {
                        let (px, py) = prev.center();
                        prev.role == "item"
                            && (prev.name == node.name || prev.name.starts_with(&node.name))
                            && (cx - px).abs() < 80
                            && (cy - py).abs() < 32
                    });
                    if is_dup_item {
                        continue;
                    }
                    item_count += 1;
                }

                // Cap repetitive identical static `text` nodes (e.g. Chess.com's 45 stacked SVG
                // "1.00" nodes at the same coordinate) so they never starve the UIA node budget!
                if node.role == "text" && !node.name.is_empty() && !node.has_focus {
                    let count = repeated_text_names.entry((node.name.clone(), rect.center())).or_insert(0);
                    *count += 1;
                    if *count > 2 {
                        continue;
                    }
                    if let Some(prev) = nodes.last() {
                        if prev.is_interactive() && prev.name == node.name {
                            continue;
                        }
                    }
                }
                element_cache.insert(node.id.clone(), (elem, rect));
                nodes.push(node);
                idx += 1;
            }
        }
    }

    // DIVE2 §Desktop: Guarantee focused control AND composer/editor inputs are NEVER starved out
    // by a giant chat sidebar or list hitting the 2400-element scan cap (e.g. WhatsApp Web!).
    if !nodes.iter().any(|n| n.has_focus) {
        if let Ok(focused) = unsafe { automation.GetFocusedElementBuildCache(cache_req) } {
            if let Some((fnode, frect)) = extract_node(&focused, idx, &win_info.rect) {
                let already = nodes
                    .iter()
                    .any(|n| n.role == fnode.role && n.rect == fnode.rect && n.name == fnode.name);
                if !already {
                    element_cache.insert(fnode.id.clone(), (focused, frect));
                    nodes.push(fnode);
                    idx += 1;
                }
            }
        }
    }
    let missing_composer =
        !nodes.iter().any(|n| matches!(n.role.as_str(), "edit" | "combo"));
    if hit_scan_cap || (missing_composer && is_browser_process(&win_info.process_name)) {
        if let Ok(cond) = build_roles_condition(automation, &["edit", "combo"]) {
            if let Ok(editors) = unsafe { root.FindAllBuildCache(TreeScope_Subtree, &cond, cache_req) } {
                let elen = unsafe { editors.Length().unwrap_or(0) }.min(32);
                for i in 0..elen {
                    let Ok(elem) = (unsafe { editors.GetElement(i) }) else {
                        continue;
                    };
                    if let Some((node, rect)) = extract_node(&elem, idx, &win_info.rect) {
                        let dup = nodes.iter().any(|n| {
                            n.role == node.role && n.rect == node.rect && n.name == node.name
                        });
                        if !dup {
                            element_cache.insert(node.id.clone(), (elem, rect));
                            nodes.push(node);
                            idx += 1;
                        }
                    }
                }
            }
        }
    }

    let browser_tabs = if is_browser_process(&win_info.process_name) {
        collect_browser_tab_elements_from_root(
            automation,
            cache_req,
            &root,
            hwnd.0 as isize,
            &win_info.process_name,
        )
        .map(|items| items.into_iter().map(|(tab, _, _)| tab).collect())
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let interactive_count = nodes.iter().filter(|n| n.is_interactive()).count();
    Ok(UiSnapshot {
        window: win_info,
        open_windows,
        browser_tabs,
        nodes,
        captured_ms: start.elapsed().as_millis() as u64,
        is_sparse: interactive_count < 3,
    })
}

fn is_primary_action_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    [
        "send", "submit", "post", "reply", "comment", "compose", "search", "message", "save",
        "apply", "confirm", "continue", "play", "pause", "like", "share", "new ",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

fn rect_intersects_viewport(rect: &Rect, win: &Rect) -> bool {
    if win.is_empty() {
        return true;
    }
    let margin = 24;
    rect.right >= win.left - margin
        && rect.left <= win.right + margin
        && rect.bottom >= win.top - margin
        && rect.top <= win.bottom + margin
}

fn extract_node(elem: &IUIAutomationElement, idx: usize, win_rect: &Rect) -> Option<(UiNode, Rect)> {
    unsafe {
        let is_offscreen = elem.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
        if is_offscreen {
            return None;
        }

        let rect_raw = elem.CachedBoundingRectangle().ok()?;
        let rect = Rect {
            left: rect_raw.left,
            top: rect_raw.top,
            right: rect_raw.right,
            bottom: rect_raw.bottom,
        };
        if rect.is_empty() || rect.width() < 2 || rect.height() < 2 {
            return None;
        }
        // Clip strictly to the visible window viewport (kills scrolled off-screen React DOM nodes!)
        if !rect_intersects_viewport(&rect, win_rect) {
            return None;
        }

        let ctrl_type = elem.CachedControlType().ok()?;
        let role = control_type_to_short_role(ctrl_type.0);
        let name = elem
            .CachedName()
            .map(|b| b.to_string())
            .unwrap_or_default()
            .trim()
            .to_string();
        let automation_id = elem
            .CachedAutomationId()
            .map(|b| b.to_string())
            .unwrap_or_default()
            .trim()
            .to_string();
        let is_enabled = elem.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
        let has_focus = elem
            .CachedHasKeyboardFocus()
            .map(|b| b.as_bool())
            .unwrap_or(false);

        let mut actions = Vec::new();
        if get_cached_bool(elem, UIA_IsInvokePatternAvailablePropertyId) {
            actions.push(UiAction::Invoke);
        }
        if get_cached_bool(elem, UIA_IsValuePatternAvailablePropertyId) {
            actions.push(UiAction::Value);
        }
        if get_cached_bool(elem, UIA_IsTogglePatternAvailablePropertyId) {
            actions.push(UiAction::Toggle);
        }
        if get_cached_bool(elem, UIA_IsSelectionItemPatternAvailablePropertyId) {
            actions.push(UiAction::Select);
        }
        if get_cached_bool(elem, UIA_IsExpandCollapsePatternAvailablePropertyId) {
            actions.push(UiAction::Expand);
        }
        if get_cached_bool(elem, UIA_IsScrollPatternAvailablePropertyId) && matches!(role, "list" | "tree" | "doc" | "pane") {
            actions.push(UiAction::Scroll);
        }

        let value = get_cached_string(elem, UIA_ValueValuePropertyId).filter(|s| !s.is_empty());

        let mut states = Vec::new();
        if !is_enabled {
            states.push("disabled");
        }
        if actions.contains(&UiAction::Toggle) {
            if let Some(t) = get_cached_i32(elem, UIA_ToggleToggleStatePropertyId) {
                states.push(if t == ToggleState_On.0 { "checked" } else { "unchecked" });
            }
        }
        if actions.contains(&UiAction::Select)
            && get_cached_bool(elem, UIA_SelectionItemIsSelectedPropertyId)
        {
            states.push("selected");
        }
        if actions.contains(&UiAction::Expand) {
            if let Some(e) = get_cached_i32(elem, UIA_ExpandCollapseExpandCollapseStatePropertyId) {
                if e == ExpandCollapseState_Expanded.0 {
                    states.push("expanded");
                } else if e == ExpandCollapseState_Collapsed.0 {
                    states.push("collapsed");
                }
            }
        }
        let state = if states.is_empty() {
            None
        } else {
            Some(states.join(","))
        };

        // Aggressively prune noisy React/Chromium wrapper divs (`group "" [inv]`, `pane ""`, etc.)
        // that have no human-readable name/value — even if they advertise InvokePattern!
        let is_container = matches!(role, "pane" | "group" | "win" | "toolbar" | "custom");
        if is_container && name.is_empty() && value.is_none() && !has_focus {
            return None;
        }
        if is_container && actions.is_empty() && value.is_none() && !has_focus && name.len() < 4 {
            return None;
        }
        if role == "link" && name.is_empty() && !has_focus {
            return None;
        }
        if role == "text" && name.is_empty() && value.is_none() {
            return None;
        }
        // Keep large unnamed canvas/board `img` containers (e.g. Chess.com 8x8 board `arrows` SVG)
        // so dynamic grid/canvas calculators can read their exact screen bounding box!
        if role == "img"
            && name.is_empty()
            && actions.is_empty()
            && (rect.width() < 260 || rect.height() < 260)
        {
            return None;
        }
        if name.is_empty() && automation_id.is_empty() && value.is_none() && actions.is_empty() {
            return None;
        }

        let node = UiNode {
            id: format!("e{}", idx),
            role: role.to_string(),
            name,
            automation_id,
            value,
            state,
            rect,
            actions,
            has_focus,
            is_enabled,
            runtime_id: Vec::new(),
        };
        Some((node, rect))
    }
}

fn get_cached_bool(elem: &IUIAutomationElement, prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID) -> bool {
    unsafe {
        elem.GetCachedPropertyValue(prop)
            .ok()
            .and_then(|v| bool::try_from(&v).ok())
            .unwrap_or(false)
    }
}

fn get_cached_i32(elem: &IUIAutomationElement, prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID) -> Option<i32> {
    unsafe {
        elem.GetCachedPropertyValue(prop)
            .ok()
            .and_then(|v| i32::try_from(&v).ok())
    }
}

fn get_cached_string(elem: &IUIAutomationElement, prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID) -> Option<String> {
    unsafe {
        elem.GetCachedPropertyValue(prop)
            .ok()
            .and_then(|v| BSTR::try_from(&v).ok())
            .map(|b| b.to_string().trim().to_string())
    }
}

fn control_type_to_short_role(ct: i32) -> &'static str {
    if ct == UIA_ButtonControlTypeId.0 || ct == UIA_SplitButtonControlTypeId.0 {
        "btn"
    } else if ct == UIA_EditControlTypeId.0 {
        "edit"
    } else if ct == UIA_HyperlinkControlTypeId.0 {
        "link"
    } else if ct == UIA_CheckBoxControlTypeId.0 {
        "chk"
    } else if ct == UIA_RadioButtonControlTypeId.0 {
        "rad"
    } else if ct == UIA_TabControlTypeId.0 || ct == UIA_TabItemControlTypeId.0 {
        "tab"
    } else if ct == UIA_MenuControlTypeId.0
        || ct == UIA_MenuBarControlTypeId.0
        || ct == UIA_MenuItemControlTypeId.0
    {
        "menu"
    } else if ct == UIA_ComboBoxControlTypeId.0 {
        "combo"
    } else if ct == UIA_ListControlTypeId.0 {
        "list"
    } else if ct == UIA_ListItemControlTypeId.0 || ct == UIA_DataItemControlTypeId.0 {
        "item"
    } else if ct == UIA_TreeControlTypeId.0 {
        "tree"
    } else if ct == UIA_TreeItemControlTypeId.0 {
        "item"
    } else if ct == UIA_TextControlTypeId.0 {
        "text"
    } else if ct == UIA_ImageControlTypeId.0 {
        "img"
    } else if ct == UIA_DocumentControlTypeId.0 {
        "doc"
    } else if ct == UIA_SliderControlTypeId.0 {
        "slider"
    } else if ct == UIA_WindowControlTypeId.0 {
        "win"
    } else if ct == UIA_PaneControlTypeId.0 {
        "pane"
    } else if ct == UIA_GroupControlTypeId.0 {
        "group"
    } else if ct == UIA_ToolBarControlTypeId.0 {
        "toolbar"
    } else {
        "custom"
    }
}

fn exec_invoke(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    unsafe {
        if let Ok(unk) = elem.GetCurrentPattern(UIA_InvokePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationInvokePattern>() {
                // Bounded modal-safe invoke (inspired by vercel-labs/agent-desktop):
                // if a button opens a blocking modal dialog, return cleanly after 450ms!
                struct SendInvoke(IUIAutomationInvokePattern);
                unsafe impl Send for SendInvoke {}
                let wrapped = SendInvoke(pat);
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                let _ = std::thread::Builder::new()
                    .name("zdive-uia-invoke".into())
                    .spawn(move || {
                        let w = wrapped;
                        let _ = tx.send(w.0.Invoke());
                    });
                match rx.recv_timeout(std::time::Duration::from_millis(450)) {
                    Ok(Ok(())) => {
                        return Ok(UiaActionResult {
                            used_pattern: true,
                            message: format!("Invoked {} via UIA InvokePattern", id),
                            center: Some(rect.center()),
                        });
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        return Ok(UiaActionResult {
                            used_pattern: true,
                            message: format!("Dispatched {} via UIA InvokePattern (dialog/async)", id),
                            center: Some(rect.center()),
                        });
                    }
                    _ => {}
                }
            }
        }
        if let Ok(unk) = elem.GetCurrentPattern(UIA_SelectionItemPatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationSelectionItemPattern>() {
                if pat.Select().is_ok() {
                    return Ok(UiaActionResult {
                        used_pattern: true,
                        message: format!("Selected {} via UIA SelectionItemPattern", id),
                        center: Some(rect.center()),
                    });
                }
            }
        }
        if let Ok(unk) = elem.GetCurrentPattern(UIA_TogglePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationTogglePattern>() {
                if pat.Toggle().is_ok() {
                    return Ok(UiaActionResult {
                        used_pattern: true,
                        message: format!("Toggled {} via UIA TogglePattern", id),
                        center: Some(rect.center()),
                    });
                }
            }
        }
        if let Ok(unk) = elem.GetCurrentPattern(UIA_LegacyIAccessiblePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationLegacyIAccessiblePattern>() {
                if pat.DoDefaultAction().is_ok() {
                    return Ok(UiaActionResult {
                        used_pattern: true,
                        message: format!("Activated {} via LegacyIAccessible.DoDefaultAction", id),
                        center: Some(rect.center()),
                    });
                }
            }
        }
    }
    Ok(UiaActionResult {
        used_pattern: false,
        message: format!("Element {} has no direct invoke pattern; use coordinate click", id),
        center: Some(rect.center()),
    })
}

fn exec_set_value(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
    value: &str,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    unsafe {
        let _ = elem.SetFocus();
        if let Ok(unk) = elem.GetCurrentPattern(UIA_ValuePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationValuePattern>() {
                let bstr = BSTR::from(value);
                if pat.SetValue(&bstr).is_ok() {
                    return Ok(UiaActionResult {
                        used_pattern: true,
                        message: format!("Set value on {} via UIA ValuePattern", id),
                        center: Some(rect.center()),
                    });
                }
            }
        }
    }
    Ok(UiaActionResult {
        used_pattern: false,
        message: format!("Focused {} (ValuePattern unavailable; use keyboard typing)", id),
        center: Some(rect.center()),
    })
}

fn exec_toggle(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    unsafe {
        if let Ok(unk) = elem.GetCurrentPattern(UIA_TogglePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationTogglePattern>() {
                pat.Toggle()?;
                return Ok(UiaActionResult {
                    used_pattern: true,
                    message: format!("Toggled {}", id),
                    center: Some(rect.center()),
                });
            }
        }
    }
    Ok(UiaActionResult {
        used_pattern: false,
        message: format!("TogglePattern unavailable on {}", id),
        center: Some(rect.center()),
    })
}

fn exec_select(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    unsafe {
        if let Ok(unk) = elem.GetCurrentPattern(UIA_SelectionItemPatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationSelectionItemPattern>() {
                pat.Select()?;
                return Ok(UiaActionResult {
                    used_pattern: true,
                    message: format!("Selected {}", id),
                    center: Some(rect.center()),
                });
            }
        }
    }
    Ok(UiaActionResult {
        used_pattern: false,
        message: format!("SelectionItemPattern unavailable on {}", id),
        center: Some(rect.center()),
    })
}

fn exec_expand(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
    expand: bool,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    unsafe {
        if let Ok(unk) = elem.GetCurrentPattern(UIA_ExpandCollapsePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationExpandCollapsePattern>() {
                if expand {
                    pat.Expand()?;
                } else {
                    pat.Collapse()?;
                }
                return Ok(UiaActionResult {
                    used_pattern: true,
                    message: format!("{} {}", if expand { "Expanded" } else { "Collapsed" }, id),
                    center: Some(rect.center()),
                });
            }
        }
    }
    Ok(UiaActionResult {
        used_pattern: false,
        message: format!("ExpandCollapsePattern unavailable on {}", id),
        center: Some(rect.center()),
    })
}

fn exec_focus(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    unsafe {
        elem.SetFocus().context("Could not focus typing target")?;
    }
    Ok(UiaActionResult {
        used_pattern: true,
        message: format!("Focused {}", id),
        center: Some(rect.center()),
    })
}

fn exec_scroll(
    cache: &HashMap<String, (IUIAutomationElement, Rect)>,
    id: &str,
    direction: &str,
) -> Result<UiaActionResult> {
    let (elem, rect) = cache
        .get(id)
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", id))?;
    let (h, v) = match direction.to_ascii_lowercase().as_str() {
        "up" => (ScrollAmount_NoAmount, ScrollAmount_LargeDecrement),
        "down" => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement),
        "left" => (ScrollAmount_LargeDecrement, ScrollAmount_NoAmount),
        "right" => (ScrollAmount_LargeIncrement, ScrollAmount_NoAmount),
        _ => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement),
    };
    unsafe {
        if let Ok(unk) = elem.GetCurrentPattern(UIA_ScrollPatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationScrollPattern>() {
                pat.Scroll(h, v)?;
                return Ok(UiaActionResult {
                    used_pattern: true,
                    message: format!("Scrolled {} {}", id, direction),
                    center: Some(rect.center()),
                });
            }
        }
    }
    Ok(UiaActionResult {
        used_pattern: false,
        message: format!("ScrollPattern unavailable on {}", id),
        center: Some(rect.center()),
    })
}

pub fn window_info_from_hwnd(hwnd: HWND, is_foreground: bool) -> WindowInfo {
    if hwnd.0.is_null() {
        return WindowInfo::default();
    }
    unsafe {
        // Non-blocking SMTO_ABORTIFHUNG WM_GETTEXT so a busy/hung window can NEVER hang Zdive!
        let mut title_buf = [0u16; 256];
        let mut copied: usize = 0;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            WPARAM(title_buf.len()),
            LPARAM(title_buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            30,
            Some(&mut copied),
        );
        let title = if ok.0 != 0 && copied > 0 {
            let n = copied.min(title_buf.len() - 1);
            String::from_utf16_lossy(&title_buf[..n])
        } else {
            String::new()
        };

        let mut class_buf = [0u16; 128];
        let class_len = GetClassNameW(hwnd, &mut class_buf) as usize;
        let class_name = String::from_utf16_lossy(&class_buf[..class_len]);

        let mut rect_raw = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect_raw);
        let rect = Rect {
            left: rect_raw.left,
            top: rect_raw.top,
            right: rect_raw.right,
            bottom: rect_raw.bottom,
        };

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process_name = process_name_from_pid(pid);

        WindowInfo {
            hwnd: hwnd.0 as isize,
            title,
            process_name,
            class_name,
            rect,
            is_minimized: IsIconic(hwnd).as_bool(),
            is_maximized: IsZoomed(hwnd).as_bool(),
            is_foreground,
        }
    }
}

fn process_name_from_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if !ok || size == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        std::path::Path::new(&full)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("")
            .to_string()
    }
}

/// Returns true for OpenGL/Vulkan/DirectX 3D viewport apps that do not expose a UIA tree
/// and would otherwise block `FindAllBuildCache` for seconds during rendering.
pub fn is_zero_uia_gpu_process(process_name: &str) -> bool {
    let p = process_name.trim().to_ascii_lowercase();
    ["blender.exe", "unity.exe", "godot", "unrealeditor"]
        .iter()
        .any(|k| p.contains(k))
}

/// Returns true for desktop web browsers whose open tabs can be enumerated and switched via UIA.
pub fn is_browser_process(process_name: &str) -> bool {
    let p = process_name.trim().to_ascii_lowercase();
    if p.is_empty() || p.contains("webview") {
        return false;
    }
    ["dia", "chrome", "msedge", "arc", "brave", "firefox", "opera", "vivaldi", "zen"]
        .iter()
        .any(|k| p.contains(k))
}

fn collect_browser_tab_elements(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    process_name: &str,
) -> Result<Vec<(BrowserTab, bool, IUIAutomationElement)>> {
    if hwnd.0.is_null() {
        return Ok(Vec::new());
    }
    let root = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, cache_req)
            .or_else(|_| automation.ElementFromHandle(hwnd))
            .context("ElementFromHandle failed for browser tab scan")?
    };
    collect_browser_tab_elements_from_root(
        automation,
        cache_req,
        &root,
        hwnd.0 as isize,
        process_name,
    )
}

/// Fast shallow child walk (max depth 6, skipping web `Document` / `ArcWebContents` subtrees)
/// that reads open browser tabs from Dia/Arc (`TabListScrollViewer` -> `ListItem`) and
/// Chrome/Edge/Brave/Firefox (`TabItem`) even while the browser window is minimized or in the background.
fn collect_browser_tab_elements_from_root(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    root: &IUIAutomationElement,
    hwnd: isize,
    process_name: &str,
) -> Result<Vec<(BrowserTab, bool, IUIAutomationElement)>> {
    let true_cond = unsafe { automation.CreateTrueCondition()? };
    let mut out: Vec<(BrowserTab, bool, IUIAutomationElement)> = Vec::new();
    let mut visited = 0usize;

    fn walk(
        elem: &IUIAutomationElement,
        true_cond: &windows::Win32::UI::Accessibility::IUIAutomationCondition,
        cache_req: &IUIAutomationCacheRequest,
        hwnd: isize,
        process_name: &str,
        depth: usize,
        visited: &mut usize,
        out: &mut Vec<(BrowserTab, bool, IUIAutomationElement)>,
    ) {
        if depth > 6 || *visited > 96 || out.len() >= 48 {
            return;
        }
        *visited += 1;

        let Ok(children) = (unsafe { elem.FindAllBuildCache(TreeScope_Children, true_cond, cache_req) }) else {
            return;
        };
        let len = unsafe { children.Length().unwrap_or(0) }.min(80);
        for i in 0..len {
            let Ok(child) = (unsafe { children.GetElement(i) }) else {
                continue;
            };
            let ct = unsafe { child.CachedControlType().map(|c| c.0).unwrap_or(0) };
            if ct == UIA_DocumentControlTypeId.0
                || ct == UIA_MenuBarControlTypeId.0
                || ct == UIA_TextControlTypeId.0
                || ct == UIA_ImageControlTypeId.0
                || ct == UIA_EditControlTypeId.0
                || ct == UIA_HyperlinkControlTypeId.0
            {
                continue;
            }
            let name = unsafe { child.CachedName().map(|b| b.to_string()).unwrap_or_default() };
            let trimmed_name = name.trim();
            if trimmed_name == "ArcWebContents" {
                continue;
            }
            let aid = unsafe {
                child
                    .CachedAutomationId()
                    .map(|b| b.to_string())
                    .unwrap_or_default()
            };

            // Dia / Arc sidebar tab container: direct ListItem children are the browser's open tabs!
            if aid == "TabListScrollViewer" {
                if let Ok(tab_children) =
                    unsafe { child.FindAllBuildCache(TreeScope_Children, true_cond, cache_req) }
                {
                    let tlen = unsafe { tab_children.Length().unwrap_or(0) }.min(48);
                    for j in 0..tlen {
                        let Ok(item) = (unsafe { tab_children.GetElement(j) }) else {
                            continue;
                        };
                        let ict = unsafe { item.CachedControlType().map(|c| c.0).unwrap_or(0) };
                        if ict != UIA_ListItemControlTypeId.0 {
                            continue;
                        }
                        let tname = unsafe {
                            item.CachedName()
                                .map(|b| b.to_string())
                                .unwrap_or_default()
                                .trim()
                                .to_string()
                        };
                        if tname.is_empty() || tname.eq_ignore_ascii_case("New Tab") {
                            continue;
                        }
                        let is_selected =
                            get_cached_bool(&item, UIA_SelectionItemIsSelectedPropertyId);
                        let has_finite_rect = unsafe {
                            item.CachedBoundingRectangle()
                                .map(|r| r.right > r.left && r.bottom > r.top)
                                .unwrap_or(false)
                        };
                        out.push((
                            BrowserTab {
                                title: tname,
                                is_selected,
                                hwnd,
                                process_name: process_name.to_string(),
                            },
                            has_finite_rect,
                            item,
                        ));
                    }
                }
                continue;
            }

            // Chrome / Edge / Brave / Firefox / Opera / Vivaldi TabItem controls
            if ct == UIA_TabItemControlTypeId.0 {
                if !trimmed_name.is_empty() && !trimmed_name.eq_ignore_ascii_case("New Tab") {
                    let is_selected =
                        get_cached_bool(&child, UIA_SelectionItemIsSelectedPropertyId);
                    let has_finite_rect = unsafe {
                        child
                            .CachedBoundingRectangle()
                            .map(|r| r.right > r.left && r.bottom > r.top)
                            .unwrap_or(false)
                    };
                    out.push((
                        BrowserTab {
                            title: trimmed_name.to_string(),
                            is_selected,
                            hwnd,
                            process_name: process_name.to_string(),
                        },
                        has_finite_rect,
                        child,
                    ));
                }
                continue;
            }

            if ct == UIA_ButtonControlTypeId.0 || ct == UIA_SplitButtonControlTypeId.0 {
                continue;
            }

            walk(
                &child,
                true_cond,
                cache_req,
                hwnd,
                process_name,
                depth + 1,
                visited,
                out,
            );
        }
    }

    walk(
        root,
        &true_cond,
        cache_req,
        hwnd,
        process_name,
        0,
        &mut visited,
        &mut out,
    );

    // Prefer tabs from the currently active space/strip (finite rect) before background spaces
    out.sort_by_key(|(_, has_rect, _)| !*has_rect);
    Ok(out)
}

pub fn score_browser_tab_match(tab_title: &str, queries: &[String]) -> usize {
    let title_low = tab_title.trim().to_ascii_lowercase();
    if title_low.is_empty() {
        return 0;
    }
    let mut best = 0usize;
    for raw_q in queries {
        let q = raw_q.trim().to_ascii_lowercase();
        if q.len() < 2 {
            continue;
        }
        let score = if title_low == q {
            100
        } else if title_low.starts_with(&q) || title_low.ends_with(&q) {
            88
        } else if title_low.contains(&q) {
            74
        } else {
            let words: Vec<&str> = q
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 2)
                .collect();
            if !words.is_empty() && words.iter().all(|w| title_low.contains(w)) {
                60
            } else {
                0
            }
        };
        if score > best {
            best = score;
        }
    }
    best
}

fn activate_browser_tab_for_hwnd(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    process_name: &str,
    queries: &[String],
) -> Result<Option<BrowserTab>> {
    let tabs = collect_browser_tab_elements(automation, cache_req, hwnd, process_name)?;
    let mut best_match: Option<(usize, bool, BrowserTab, IUIAutomationElement)> = None;
    for (tab, has_rect, elem) in tabs {
        let score = score_browser_tab_match(&tab.title, queries);
        if score == 0 {
            continue;
        }
        let better = match &best_match {
            None => true,
            Some((best_score, best_rect, _, _)) => {
                score > *best_score || (score == *best_score && has_rect && !*best_rect)
            }
        };
        if better {
            best_match = Some((score, has_rect, tab, elem));
        }
    }

    let Some((_, _, tab, elem)) = best_match else {
        return Ok(None);
    };
    if tab.is_selected {
        return Ok(Some(tab));
    }

    unsafe {
        if let Ok(unk) = elem.GetCurrentPattern(UIA_SelectionItemPatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationSelectionItemPattern>() {
                if pat.Select().is_ok() {
                    return Ok(Some(tab));
                }
            }
        }
        if let Ok(unk) = elem.GetCurrentPattern(UIA_InvokePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationInvokePattern>() {
                if pat.Invoke().is_ok() {
                    return Ok(Some(tab));
                }
            }
        }
        if let Ok(unk) = elem.GetCurrentPattern(UIA_LegacyIAccessiblePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationLegacyIAccessiblePattern>() {
                if pat.DoDefaultAction().is_ok() {
                    return Ok(Some(tab));
                }
            }
        }
    }
    Err(anyhow!(
        "Matched browser tab '{}' but none of SelectionItem/Invoke/LegacyIAccessible succeeded",
        tab.title
    ))
}

/// Returns true for any window belonging to Zdive itself (`zdive.exe`, companion window,
/// Dynamic Notch, ghost cursor, or annotation overlay) so the agent NEVER targets or focuses itself.
pub fn is_self_window(info: &WindowInfo) -> bool {
    let proc_low = info.process_name.trim().to_ascii_lowercase();
    if proc_low == "zdive.exe" || proc_low == "zdive" {
        return true;
    }
    let title_low = info.title.trim().to_ascii_lowercase();
    matches!(
        title_low.as_str(),
        "zdive"
            | "zdive cursor"
            | "zdive dynamic notch"
            | "zdive annotations"
            | "zdive screen annotations"
            | "zdive dive lens"
    )
}

fn role_to_control_type_id(role: &str) -> Option<i32> {
    match role.trim().to_ascii_lowercase().as_str() {
        "btn" | "button" => Some(UIA_ButtonControlTypeId.0),
        "edit" | "input" | "composer" => Some(UIA_EditControlTypeId.0),
        "combo" | "combobox" => Some(UIA_ComboBoxControlTypeId.0),
        "link" | "hyperlink" => Some(UIA_HyperlinkControlTypeId.0),
        "chk" | "checkbox" => Some(UIA_CheckBoxControlTypeId.0),
        "rad" | "radio" => Some(UIA_RadioButtonControlTypeId.0),
        "tab" | "tabitem" => Some(UIA_TabItemControlTypeId.0),
        "menu" | "menuitem" => Some(UIA_MenuItemControlTypeId.0),
        "item" | "listitem" => Some(UIA_ListItemControlTypeId.0),
        "doc" | "document" => Some(UIA_DocumentControlTypeId.0),
        "text" => Some(UIA_TextControlTypeId.0),
        "slider" => Some(UIA_SliderControlTypeId.0),
        _ => None,
    }
}

fn build_roles_condition(
    automation: &IUIAutomation,
    roles: &[&str],
) -> Result<windows::Win32::UI::Accessibility::IUIAutomationCondition> {
    let ids: Vec<i32> = roles
        .iter()
        .filter_map(|r| role_to_control_type_id(r))
        .collect();
    if ids.is_empty() {
        return Ok(unsafe { automation.CreateTrueCondition()? });
    }
    unsafe {
        let mut cond = automation.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &windows::core::VARIANT::from(ids[0]),
        )?;
        for &ct in &ids[1..] {
            let next = automation.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &windows::core::VARIANT::from(ct),
            )?;
            cond = automation.CreateOrCondition(&cond, &next)?;
        }
        Ok(cond)
    }
}

fn query_focused_element(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    element_cache: &mut HashMap<String, (IUIAutomationElement, Rect)>,
) -> Result<Option<UiNode>> {
    let Ok(elem) = (unsafe { automation.GetFocusedElementBuildCache(cache_req) }) else {
        return Ok(None);
    };
    let fg = unsafe { GetForegroundWindow() };
    let win_rect = window_info_from_hwnd(fg, true).rect;
    let Some((mut node, rect)) = extract_node(&elem, 0, &win_rect) else {
        return Ok(None);
    };
    node.id = "qf0".to_string();
    element_cache.insert(node.id.clone(), (elem, rect));
    Ok(Some(node))
}

fn query_controls_targeted(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    roles: &[String],
    name_hint: Option<&str>,
    limit: usize,
    element_cache: &mut HashMap<String, (IUIAutomationElement, Rect)>,
) -> Result<Vec<UiNode>> {
    if hwnd.0.is_null() {
        return Ok(Vec::new());
    }
    let win_info = window_info_from_hwnd(hwnd, true);
    if is_zero_uia_gpu_process(&win_info.process_name) {
        return Ok(Vec::new());
    }
    let root = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, cache_req)
            .or_else(|_| automation.ElementFromHandle(hwnd))
            .context("ElementFromHandle failed for targeted query")?
    };
    let role_refs: Vec<&str> = roles.iter().map(String::as_str).collect();
    let role_cond = build_roles_condition(automation, &role_refs)?;
    let visible_cond = unsafe {
        automation
            .CreatePropertyCondition(
                UIA_IsOffscreenPropertyId,
                &windows::core::VARIANT::from(false),
            )
            .ok()
    };
    let cond = match visible_cond {
        Some(vc) => unsafe { automation.CreateAndCondition(&role_cond, &vc)? },
        None => role_cond,
    };
    let arr = unsafe { root.FindAllBuildCache(TreeScope_Subtree, &cond, cache_req)? };
    let len = unsafe { arr.Length().unwrap_or(0) }.min(400);
    let hint_low = name_hint
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty());

    let mut out = Vec::new();
    let mut seq = 1usize;
    for i in 0..len {
        let Ok(elem) = (unsafe { arr.GetElement(i) }) else {
            continue;
        };
        let Some((mut node, rect)) = extract_node(&elem, seq, &win_info.rect) else {
            continue;
        };
        if let Some(ref hint) = hint_low {
            let matches_hint = node.name.to_ascii_lowercase().contains(hint)
                || node.automation_id.to_ascii_lowercase().contains(hint)
                || node
                    .value
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(hint));
            if !matches_hint && !node.has_focus {
                continue;
            }
        }
        node.id = format!("q{seq}");
        element_cache.insert(node.id.clone(), (elem, rect));
        out.push(node);
        seq += 1;
        if out.len() >= limit.max(1) {
            break;
        }
    }
    Ok(out)
}

fn query_region_elements(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    region: Rect,
    limit: usize,
    element_cache: &mut HashMap<String, (IUIAutomationElement, Rect)>,
) -> Result<Vec<UiNode>> {
    if hwnd.0.is_null() || region.is_empty() {
        return Ok(Vec::new());
    }
    let win_info = window_info_from_hwnd(hwnd, true);
    if is_zero_uia_gpu_process(&win_info.process_name) {
        return Ok(Vec::new());
    }
    let root = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, cache_req)
            .or_else(|_| automation.ElementFromHandle(hwnd))
            .context("ElementFromHandle failed for region query")?
    };
    let cond = unsafe {
        automation
            .CreatePropertyCondition(
                UIA_IsOffscreenPropertyId,
                &windows::core::VARIANT::from(false),
            )
            .or_else(|_| automation.CreateTrueCondition())?
    };
    let arr = unsafe { root.FindAllBuildCache(TreeScope_Subtree, &cond, cache_req)? };
    let len = unsafe { arr.Length().unwrap_or(0) }.min(2400);

    let mut matched: Vec<(i64, UiNode, IUIAutomationElement, Rect)> = Vec::new();
    for i in 0..len {
        let Ok(elem) = (unsafe { arr.GetElement(i) }) else {
            continue;
        };
        let Some((node, rect)) = extract_node(&elem, (i + 1) as usize, &win_info.rect) else {
            continue;
        };
        if !rect.intersects(&region) {
            continue;
        }
        matched.push((rect.area(), node, elem, rect));
    }

    // Smallest area first so the innermost specific control under a Dive Lens circle/point wins!
    matched.sort_by_key(|(area, node, _, _)| (!node.is_interactive(), *area));
    let mut out = Vec::new();
    for (idx, (_, mut node, elem, rect)) in matched.into_iter().take(limit.max(1)).enumerate() {
        node.id = format!("l{}", idx + 1);
        element_cache.insert(node.id.clone(), (elem, rect));
        out.push(node);
    }
    Ok(out)
}

fn expand_element_subtree(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    element_id: &str,
    limit: usize,
    element_cache: &mut HashMap<String, (IUIAutomationElement, Rect)>,
) -> Result<Vec<UiNode>> {
    let (root, win_rect) = element_cache
        .get(element_id)
        .cloned()
        .ok_or_else(|| anyhow!("element '{}' not in latest UIA snapshot", element_id))?;
    let cond = unsafe { automation.CreateTrueCondition()? };
    let arr = unsafe { root.FindAllBuildCache(TreeScope_Subtree, &cond, cache_req)? };
    let len = unsafe { arr.Length().unwrap_or(0) }.min(128);
    let mut out = Vec::new();
    let mut seq = 1usize;
    for i in 0..len {
        let Ok(elem) = (unsafe { arr.GetElement(i) }) else {
            continue;
        };
        let Some((mut node, rect)) = extract_node(&elem, seq, &win_rect) else {
            continue;
        };
        node.id = format!("s{seq}");
        element_cache.insert(node.id.clone(), (elem, rect));
        out.push(node);
        seq += 1;
        if out.len() >= limit.max(1) {
            break;
        }
    }
    Ok(out)
}

pub fn enumerate_visible_windows() -> Vec<WindowInfo> {
    struct Ctx {
        fg: HWND,
        self_pid: u32,
        list: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == ctx.self_pid {
            return BOOL(1);
        }
        let info = window_info_from_hwnd(hwnd, hwnd == ctx.fg);
        if info.title.trim().is_empty() {
            return BOOL(1);
        }
        if info.class_name == "Progman"
            || info.class_name == "WorkerW"
            || is_self_window(&info)
        {
            return BOOL(1);
        }
        if info.rect.width() < 60 && !info.is_minimized {
            return BOOL(1);
        }
        ctx.list.push(info);
        BOOL(1)
    }

    let fg = unsafe { GetForegroundWindow() };
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut ctx = Ctx {
        fg,
        self_pid,
        list: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.list
}
