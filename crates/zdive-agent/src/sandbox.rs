use crate::harness::AgentHarness;
use anyhow::{anyhow, Result};
use zdive_core::AppConfig;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowTextW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetWindowTextW, ShowWindow, TranslateMessage,
    BM_GETCHECK, CS_HREDRAW, CS_VREDRAW, HMENU, MSG, SW_SHOWNORMAL, WM_COMMAND, WM_DESTROY,
    WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

const ID_EDIT_QUERY: usize = 101;
const ID_BTN_SUBMIT: usize = 102;
const ID_CHK_TURBO: usize = 103;
const ID_BTN_COUNTER: usize = 104;
const ID_LBL_STATUS: usize = 105;

const BS_AUTOCHECKBOX_U32: u32 = 0x0003;
const ES_AUTOHSCROLL_U32: u32 = 0x0080;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxState {
    #[serde(default)]
    pub hwnd: isize,
    pub query_text: String,
    pub submitted_text: String,
    pub turbo_enabled: bool,
    pub counter: i32,
    pub status_label: String,
}

static SANDBOX_STATE: std::sync::OnceLock<Arc<Mutex<SandboxState>>> = std::sync::OnceLock::new();
static SANDBOX_CTRLS: std::sync::OnceLock<Arc<Mutex<(isize, isize, isize)>>> =
    std::sync::OnceLock::new();
static SANDBOX_STATE_FILE: std::sync::OnceLock<Arc<Mutex<Option<PathBuf>>>> =
    std::sync::OnceLock::new();

fn shared_state() -> &'static Arc<Mutex<SandboxState>> {
    SANDBOX_STATE.get_or_init(|| Arc::new(Mutex::new(SandboxState::default())))
}

fn shared_ctrls() -> &'static Arc<Mutex<(isize, isize, isize)>> {
    SANDBOX_CTRLS.get_or_init(|| Arc::new(Mutex::new((0, 0, 0))))
}

fn shared_state_file() -> &'static Arc<Mutex<Option<PathBuf>>> {
    SANDBOX_STATE_FILE.get_or_init(|| Arc::new(Mutex::new(None)))
}

/// Cross-process handle to the native Win32 Sandbox Target window (`zdive sandbox-window`).
/// Running out-of-process ensures authentic cross-process Windows UIA testing without COM re-entrancy.
pub struct SandboxHandle {
    pub hwnd: isize,
    child: Child,
    state_file: PathBuf,
}

impl SandboxHandle {
    pub fn spawn() -> Result<Self> {
        let exe = std::env::current_exe()?;
        let state_file = std::env::temp_dir().join(format!(
            "zdive-sandbox-{}.json",
            uuid::Uuid::new_v4()
        ));

        let mut child = Command::new(exe)
            .arg("sandbox-window")
            .arg("--state-file")
            .arg(&state_file)
            .spawn()?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut hwnd_found = 0isize;
        while Instant::now() < deadline {
            if let Ok(raw) = std::fs::read_to_string(&state_file) {
                if let Ok(st) = serde_json::from_str::<SandboxState>(&raw) {
                    if st.hwnd != 0 {
                        hwnd_found = st.hwnd;
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }

        if hwnd_found == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("sandbox-window did not appear within 5s"));
        }

        Ok(Self {
            hwnd: hwnd_found,
            child,
            state_file,
        })
    }

    pub fn state(&self) -> SandboxState {
        if let Ok(raw) = std::fs::read_to_string(&self.state_file) {
            if let Ok(st) = serde_json::from_str::<SandboxState>(&raw) {
                return st;
            }
        }
        SandboxState::default()
    }

    pub fn close(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.state_file);
    }
}

impl Drop for SandboxHandle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.state_file);
    }
}

/// Entry point invoked by `zdive sandbox-window --state-file <path>`.
pub fn run_sandbox_window_process(state_file: &Path) -> Result<()> {
    *shared_state_file().lock() = Some(state_file.to_path_buf());
    let hwnd = create_sandbox_window()?;
    {
        let mut st = shared_state().lock();
        *st = SandboxState {
            hwnd: hwnd.0 as isize,
            query_text: String::new(),
            submitted_text: String::new(),
            turbo_enabled: false,
            counter: 0,
            status_label: "Status: Ready | Count: 0 | Turbo: OFF".into(),
        };
        persist_sandbox_state(&st);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

fn persist_sandbox_state(st: &SandboxState) {
    if let Some(ref path) = *shared_state_file().lock() {
        if let Ok(json) = serde_json::to_string(st) {
            let _ = std::fs::write(path, json);
        }
    }
}

unsafe extern "system" fn sandbox_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let ctrl_id = (wparam.0 & 0xFFFF) as usize;
            let (edit_h, chk_h, lbl_h) = *shared_ctrls().lock();
            let edit_hwnd = HWND(edit_h as *mut core::ffi::c_void);
            let chk_hwnd = HWND(chk_h as *mut core::ffi::c_void);
            let lbl_hwnd = HWND(lbl_h as *mut core::ffi::c_void);

            let mut updated = false;
            {
                let mut st = shared_state().lock();
                if ctrl_id == ID_BTN_SUBMIT {
                    let mut buf = [0u16; 256];
                    let len = unsafe { GetWindowTextW(edit_hwnd, &mut buf) } as usize;
                    st.query_text = String::from_utf16_lossy(&buf[..len]);
                    st.submitted_text = st.query_text.clone();
                    updated = true;
                } else if ctrl_id == ID_CHK_TURBO {
                    let checked = unsafe { SendMessageW(chk_hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)) };
                    st.turbo_enabled = checked.0 != 0;
                    updated = true;
                } else if ctrl_id == ID_BTN_COUNTER {
                    st.counter += 1;
                    updated = true;
                }
                if updated {
                    st.status_label = format!(
                        "Status: {} | Count: {} | Turbo: {}",
                        if st.submitted_text.is_empty() {
                            "Ready".to_string()
                        } else {
                            format!("Submitted {}", st.submitted_text)
                        },
                        st.counter,
                        if st.turbo_enabled { "ON" } else { "OFF" }
                    );
                    persist_sandbox_state(&st);
                    let wide: Vec<u16> = st
                        .status_label
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    unsafe {
                        let _ = SetWindowTextW(lbl_hwnd, windows::core::PCWSTR(wide.as_ptr()));
                    }
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_sandbox_window() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("ZdiveSandboxWindowClass");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(sandbox_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            w!("Zdive Sandbox Target"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            180,
            180,
            460,
            260,
            None,
            None,
            hinstance,
            None,
        )?;

        let edit = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL_U32),
            20,
            24,
            280,
            30,
            hwnd,
            HMENU(ID_EDIT_QUERY as *mut core::ffi::c_void),
            hinstance,
            None,
        )?;

        let _submit = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            w!("Submit Query"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            312,
            24,
            116,
            30,
            hwnd,
            HMENU(ID_BTN_SUBMIT as *mut core::ffi::c_void),
            hinstance,
            None,
        )?;

        let chk = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            w!("Enable Turbo"),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX_U32),
            20,
            74,
            160,
            28,
            hwnd,
            HMENU(ID_CHK_TURBO as *mut core::ffi::c_void),
            hinstance,
            None,
        )?;

        let _counter = CreateWindowExW(
            Default::default(),
            w!("BUTTON"),
            w!("Increment Counter"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            200,
            72,
            160,
            32,
            hwnd,
            HMENU(ID_BTN_COUNTER as *mut core::ffi::c_void),
            hinstance,
            None,
        )?;

        let lbl = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("Status: Ready | Count: 0 | Turbo: OFF"),
            WS_CHILD | WS_VISIBLE,
            20,
            132,
            410,
            44,
            hwnd,
            HMENU(ID_LBL_STATUS as *mut core::ffi::c_void),
            hinstance,
            None,
        )?;

        *shared_ctrls().lock() = (edit.0 as isize, chk.0 as isize, lbl.0 as isize);

        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        Ok(hwnd)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TestMode {
    Sandbox,
    Live,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestCaseResult {
    pub name: String,
    pub mode: TestMode,
    pub passed: bool,
    pub steps: usize,
    pub duration_ms: u64,
    pub details: String,
    pub run_id: Option<String>,
}

/// Runs deterministic UIA + executor tests directly against the out-of-process Win32 Sandbox Window.
pub async fn run_sandbox_deterministic_tests(
    harness: &AgentHarness,
    cfg: &AppConfig,
) -> Vec<TestCaseResult> {
    let mut results = Vec::new();
    let started = Instant::now();
    let sandbox = match SandboxHandle::spawn() {
        Ok(s) => s,
        Err(e) => {
            results.push(TestCaseResult {
                name: "Sandbox Window Spawn".into(),
                mode: TestMode::Sandbox,
                passed: false,
                steps: 0,
                duration_ms: 0,
                details: format!("{e:#}"),
                run_id: None,
            });
            return results;
        }
    };

    let _ = harness.executor.focus_hwnd(sandbox.hwnd);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let snap = harness.executor.uia.snapshot_window(sandbox.hwnd, 40).await;
    let Ok(snap) = snap else {
        sandbox.close();
        results.push(TestCaseResult {
            name: "Sandbox UIA Snapshot".into(),
            mode: TestMode::Sandbox,
            passed: false,
            steps: 0,
            duration_ms: started.elapsed().as_millis() as u64,
            details: "Failed to capture UIA snapshot of sandbox window".into(),
            run_id: None,
        });
        return results;
    };

    let has_submit = snap.find_node(None, Some("Submit Query")).is_some();
    let has_turbo = snap.find_node(None, Some("Enable Turbo")).is_some();
    let has_counter = snap.find_node(None, Some("Increment Counter")).is_some();
    let edit_id = snap
        .nodes
        .iter()
        .find(|n| n.role == "edit")
        .map(|n| n.id.clone());

    results.push(TestCaseResult {
        name: "Sandbox UIA Tree Discovery".into(),
        mode: TestMode::Sandbox,
        passed: has_submit && has_turbo && has_counter && edit_id.is_some(),
        steps: 1,
        duration_ms: snap.captured_ms,
        details: format!(
            "Found {} nodes (submit={}, turbo={}, counter={}, edit={:?})",
            snap.nodes.len(),
            has_submit,
            has_turbo,
            has_counter,
            edit_id
        ),
        run_id: None,
    });

    // Test direct UIA typing, clicking, toggling, and incrementing
    let t2 = Instant::now();
    let mut current_snap = snap;
    if let Some(eid) = edit_id {
        if let Ok(r) = harness
            .executor
            .execute(
                "type_text",
                &serde_json::json!({ "id": eid, "text": "Zdive Fast", "clear": true }),
                Some(&current_snap),
                cfg,
            )
            .await
        {
            if let Some(ns) = r.new_snapshot {
                current_snap = ns;
            }
        }
    }
    let _ = harness
        .executor
        .execute(
            "click",
            &serde_json::json!({ "name": "Submit Query" }),
            Some(&current_snap),
            cfg,
        )
        .await;
    let _ = harness
        .executor
        .execute(
            "toggle",
            &serde_json::json!({ "name": "Enable Turbo" }),
            Some(&current_snap),
            cfg,
        )
        .await;
    let _ = harness
        .executor
        .execute(
            "click",
            &serde_json::json!({ "name": "Increment Counter" }),
            Some(&current_snap),
            cfg,
        )
        .await;

    tokio::time::sleep(Duration::from_millis(120)).await;
    let st = sandbox.state();
    let passed = st.submitted_text == "Zdive Fast" && st.turbo_enabled && st.counter >= 1;
    results.push(TestCaseResult {
        name: "Sandbox Native UIA Execution (Type + Submit + Toggle + Click)".into(),
        mode: TestMode::Sandbox,
        passed,
        steps: 4,
        duration_ms: t2.elapsed().as_millis() as u64,
        details: st.status_label,
        run_id: None,
    });

    // Exercise the fallback directly, without a UIA ID. Verify the actual button
    // received it and observe the cursor without moving it, even to restore it.
    let pointer = || {
        let mut point = windows::Win32::Foundation::POINT::default();
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point).ok()?; }
        Some((point.x, point.y))
    };
    let begin = Instant::now();
    let before = pointer();
    let pressed = current_snap.find_node(None, Some("Increment Counter")).is_some_and(|n| {
        let (x,y) = n.center();
        zdive_cursor::mouse_click(sandbox.hwnd, x, y, false, false).is_ok()
    });
    while pressed && begin.elapsed() < Duration::from_millis(350) && sandbox.state().counter <= st.counter {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let after = pointer();
    let clicked = sandbox.state().counter == st.counter + 1;
    let stationary = before.is_some() && before == after;
    results.push(TestCaseResult {
        name: "Targeted click without moving the Windows pointer".into(),
        mode: TestMode::Sandbox, passed: pressed && clicked && stationary, steps: 1,
        duration_ms: begin.elapsed().as_millis() as u64,
        details: format!("Counter advanced: {clicked}. Pointer unchanged: {stationary}."),
        run_id: None,
    });
    sandbox.close();
    results
}

/// Runs an end-to-end LLM-driven test case in either Sandbox or Live Desktop mode.
pub async fn run_test_case(
    harness: &AgentHarness,
    cfg: &AppConfig,
    name: impl Into<String>,
    goal: impl Into<String>,
    mode: TestMode,
) -> TestCaseResult {
    let name = name.into();
    let goal = goal.into();
    let started = Instant::now();

    let sandbox = if mode == TestMode::Sandbox {
        SandboxHandle::spawn().ok()
    } else {
        None
    };
    if mode == TestMode::Sandbox && sandbox.is_none() {
        return TestCaseResult {
            name, mode, passed: false, steps: 0,
            duration_ms: started.elapsed().as_millis() as u64,
            details: "Could not open the sandbox. Desktop left untouched.".into(),
            run_id: None,
        };
    }
    let pinned = sandbox.as_ref().map(|s| s.hwnd);

    let outcome = harness.run_task(&goal, cfg.clone(), pinned).await;

    let mut passed = false;
    let details;
    let mut steps = 0;
    let mut run_id = None;

    match outcome {
        Ok(out) => {
            steps = out.steps_taken;
            run_id = Some(out.run_id);
            if let Some(ref sb) = sandbox {
                let st = sb.state();
                passed = out.success
                    && (!st.submitted_text.is_empty() || st.counter > 0 || st.turbo_enabled);
                details = format!("Agent: {} | Sandbox: {}", out.summary, st.status_label);
            } else {
                passed = out.success;
                details = out.summary;
            }
        }
        Err(e) => {
            details = format!("Error: {e:#}");
        }
    }

    if let Some(sb) = sandbox {
        sb.close();
    }

    TestCaseResult {
        name,
        mode,
        passed,
        steps,
        duration_ms: started.elapsed().as_millis() as u64,
        details,
        run_id,
    }
}
