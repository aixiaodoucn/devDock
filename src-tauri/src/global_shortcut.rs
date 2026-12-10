//! 桌面全局快捷键。原生注册和事件分发均在窗口主线程执行。
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::AppHandle;

pub const DEFAULT_SHORTCUT: &str = "Super+Control+D";
type Result<T = ()> = std::result::Result<T, String>;
static RECORDING: AtomicBool = AtomicBool::new(false);

pub fn set_recording(recording: bool) {
    RECORDING.store(recording, Ordering::Relaxed);
}

// 修饰键位与 Win32 MOD_* 标志一致。
const ALT: u32 = 1;
const CONTROL: u32 = 2;
const SHIFT: u32 = 4;
const SUPER: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shortcut {
    mods: u32,
    vk: u8,
}

fn parse(input: &str) -> Result<Option<Shortcut>> {
    if input.is_empty() {
        return Ok(None);
    }
    // 与录制框保持同一规范：修饰键按顺序出现，主键按物理键位表示。
    let mut key = input;
    let mut mods = 0;
    for (prefix, mask) in [
        ("Super+", SUPER),
        ("Control+", CONTROL),
        ("Alt+", ALT),
        ("Shift+", SHIFT),
    ] {
        if let Some(rest) = key.strip_prefix(prefix) {
            mods |= mask;
            key = rest;
        }
    }
    if mods & (SUPER | CONTROL | ALT) == 0 {
        return Err("全局快捷键至少需要 Super、Control 或 Alt 中的一个修饰键".into());
    }
    let vk = match key.as_bytes() {
        [c @ (b'A'..=b'Z' | b'0'..=b'9')] => *c,
        [b'F', n @ b'1'..=b'9'] => 0x70 + n - b'1',
        [b'F', b'1', n @ b'0'..=b'2'] => 0x79 + n - b'0',
        _ => return Err(format!("无效的快捷键组合：{input}")),
    };
    Ok(Some(Shortcut { mods, vk }))
}

pub fn validate(input: &str) -> Result {
    parse(input).map(|_| ())
}

pub fn setup(app: &AppHandle, input: &str) -> Result {
    rebind(app, input)
}

pub fn rebind(app: &AppHandle, input: &str) -> Result {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let key = parse(input)?;
        let label = input.to_owned();
        let handle = app.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // Wry 在主线程内直接执行闭包；只有从工作线程调用才排队，因此可以同步等待。
        app.run_on_main_thread(move || {
            let _ = tx.send(runtime::bind(handle, key, label));
        })
        .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app;
        if input.is_empty() {
            return Ok(());
        }
        Err("当前平台不支持全局快捷键".into())
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod runtime {
    use super::*;
    use std::cell::RefCell;
    use tauri::{Emitter, Manager};

    struct Binding {
        app: AppHandle,
        key: Shortcut,
        label: String,
        id: u32,
        native: platform::Handle,
    }
    thread_local! { static ACTIVE: RefCell<Option<Binding>> = const { RefCell::new(None) }; }

    pub(super) fn bind(app: AppHandle, key: Option<Shortcut>, label: String) -> Result {
        ACTIVE.with_borrow_mut(|active| {
            if let (Some(old), Some(key)) = (active.as_mut(), key) {
                if old.key == key {
                    old.label = label;
                    return Ok(());
                }
            }
            // 交替使用两个事件 ID。先注册新组合，成功后才释放旧组合，避免冲突使原快捷键失效。
            let id = active.as_ref().map_or(0x4440, |old| old.id ^ 1);
            let next = key
                .map(|key| {
                    platform::register(&app, key, id).map(|native| Binding {
                        app,
                        key,
                        label,
                        id,
                        native,
                    })
                })
                .transpose()?;
            if let Some(old) = active {
                if let Err(err) = platform::unregister(old.native) {
                    if let Some(next) = next {
                        platform::unregister(next.native)?;
                    }
                    return Err(err);
                }
            }
            *active = next;
            Ok(())
        })
    }

    pub(super) fn dispatch(id: u32) -> bool {
        // 窗口操作可能同步触发新的原生消息；先释放状态借用，再调用窗口 API。
        let target = ACTIVE.with(|active| {
            active.try_borrow().ok().and_then(|slot| {
                slot.as_ref()
                    .filter(|b| b.id == id)
                    .map(|b| (b.app.clone(), b.label.clone()))
            })
        });
        let Some((app, label)) = target else {
            return false;
        };
        if let Err(e) = toggle(&app, label) {
            eprintln!("全局快捷键无法切换主窗口：{e}");
        }
        true
    }

    fn toggle(app: &AppHandle, label: String) -> Result {
        let window = app.get_webview_window("main").ok_or("主窗口不存在")?;
        let focused = window.is_focused().map_err(|e| e.to_string())?;
        if focused && RECORDING.load(Ordering::Relaxed) {
            return window
                .emit_to("main", "global-shortcut-recorded", label)
                .map_err(|e| e.to_string());
        }
        let visible = window.is_visible().map_err(|e| e.to_string())?;
        let minimized = window.is_minimized().map_err(|e| e.to_string())?;
        if focused && visible && !minimized {
            return window.hide().map_err(|e| e.to_string());
        }
        #[cfg(target_os = "macos")]
        app.show().map_err(|e| e.to_string())?;
        window.show().map_err(|e| e.to_string())?;
        if minimized {
            window.unminimize().map_err(|e| e.to_string())?;
        }
        window.set_focus().map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{cell::Cell, ffi::c_void, ptr::null_mut};
    pub(super) type Handle = *mut c_void;
    const SIGNATURE: u32 = u32::from_be_bytes(*b"DDhk");
    #[repr(C)]
    struct HotKeyId {
        signature: u32,
        id: u32,
    }
    #[repr(C)]
    struct EventType {
        class: u32,
        kind: u32,
    }
    type Callback = unsafe extern "C" fn(Handle, Handle, Handle) -> i32;
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn GetEventDispatcherTarget() -> Handle;
        fn InstallEventHandler(
            target: Handle,
            handler: Callback,
            count: usize,
            types: *const EventType,
            data: Handle,
            out: *mut Handle,
        ) -> i32;
        fn GetEventParameter(
            event: Handle,
            name: u32,
            ty: u32,
            actual_ty: *mut u32,
            size: usize,
            actual_size: *mut usize,
            data: Handle,
        ) -> i32;
        fn RegisterEventHotKey(
            code: u32,
            mods: u32,
            id: HotKeyId,
            target: Handle,
            options: u32,
            out: *mut Handle,
        ) -> i32;
        fn UnregisterEventHotKey(hotkey: Handle) -> i32;
    }
    thread_local! { static INSTALLED: Cell<bool> = const { Cell::new(false) }; }

    unsafe extern "C" fn on_key(_: Handle, event: Handle, _: Handle) -> i32 {
        let mut id = HotKeyId {
            signature: 0,
            id: 0,
        };
        let status = GetEventParameter(
            event,
            u32::from_be_bytes(*b"----"),
            u32::from_be_bytes(*b"hkid"),
            null_mut(),
            size_of::<HotKeyId>(),
            null_mut(),
            (&mut id as *mut HotKeyId).cast(),
        );
        if status == 0 && id.signature == SIGNATURE && runtime::dispatch(id.id) {
            0
        } else {
            -9874 /* eventNotHandledErr */
        }
    }

    fn keycode(vk: u8) -> u32 {
        // 按虚拟键码索引 Carbon 的 ANSI 物理键位（Events.h）。
        u32::from(match vk {
            b'A'..=b'Z' => [
                0x00u8, 0x0b, 0x08, 0x02, 0x0e, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2e,
                0x2d, 0x1f, 0x23, 0x0c, 0x0f, 0x01, 0x11, 0x20, 0x09, 0x0d, 0x07, 0x10, 0x06,
            ][usize::from(vk - b'A')],
            b'0'..=b'9' => {
                [0x1d, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1a, 0x1c, 0x19][usize::from(vk - b'0')]
            }
            0x70..=0x7b => [
                0x7a, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6d, 0x67, 0x6f,
            ][usize::from(vk - 0x70)],
            _ => unreachable!("解析器仅返回支持的键码"),
        })
    }

    fn check(status: i32, operation: &str) -> Result {
        if status == 0 {
            Ok(())
        } else {
            Err(format!("{operation}失败（macOS {status}）"))
        }
    }
    pub(super) fn register(_: &AppHandle, key: Shortcut, id: u32) -> Result<Handle> {
        // 分发器与常驻进程的事件处理函数都只在主线程上安装和使用。
        unsafe {
            let target = GetEventDispatcherTarget();
            INSTALLED.with(|installed| -> Result {
                if !installed.get() {
                    // 监听松键事件，避免长按时反复切换窗口。
                    let event_type = EventType {
                        class: u32::from_be_bytes(*b"keyb"),
                        kind: 6,
                    };
                    check(
                        InstallEventHandler(target, on_key, 1, &event_type, null_mut(), null_mut()),
                        "安装快捷键事件处理器",
                    )?;
                    installed.set(true);
                }
                Ok(())
            })?;
            let mods = (key.mods & SUPER) << 5
                | (key.mods & CONTROL) << 11
                | (key.mods & ALT) << 11
                | (key.mods & SHIFT) << 7;
            let mut hotkey = null_mut();
            check(
                RegisterEventHotKey(
                    keycode(key.vk),
                    mods,
                    HotKeyId {
                        signature: SIGNATURE,
                        id,
                    },
                    target,
                    1,
                    &mut hotkey,
                ),
                "注册快捷键（可能已被占用）",
            )?;
            Ok(hotkey)
        }
    }
    pub(super) fn unregister(handle: Handle) -> Result {
        check(unsafe { UnregisterEventHotKey(handle) }, "注销快捷键")
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use tauri::Manager;
    type Hwnd = *mut c_void;
    pub(super) type Handle = (Hwnd, i32);
    type Subclass = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;
    #[link(name = "user32")]
    extern "system" {
        fn RegisterHotKey(hwnd: Hwnd, id: i32, mods: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: Hwnd, id: i32) -> i32;
    }
    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(hwnd: Hwnd, handler: Subclass, id: usize, data: usize) -> i32;
        fn DefSubclassProc(hwnd: Hwnd, msg: u32, w: usize, l: isize) -> isize;
    }
    unsafe extern "system" fn on_message(
        hwnd: Hwnd,
        msg: u32,
        w: usize,
        l: isize,
        _: usize,
        _: usize,
    ) -> isize {
        if msg == 0x0312 /* WM_HOTKEY */ && runtime::dispatch(w as u32) {
            return 0;
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
    pub(super) fn register(app: &AppHandle, key: Shortcut, id: u32) -> Result<Handle> {
        let hwnd = app
            .get_webview_window("main")
            .ok_or("主窗口不存在")?
            .hwnd()
            .map_err(|e| e.to_string())?
            .0;
        // 不使用键盘钩子，交由 Windows 判断占用并拒绝保留组合。
        unsafe {
            if SetWindowSubclass(hwnd, on_message, 0x4444484b, 0) == 0 {
                return Err("无法安装快捷键窗口消息处理器".into());
            }
            if RegisterHotKey(
                hwnd,
                id as i32,
                key.mods | 0x4000, /* MOD_NOREPEAT */
                key.vk.into(),
            ) == 0
            {
                return Err(format!(
                    "注册快捷键失败（可能已被系统或其他程序占用）：{}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok((hwnd, id as i32))
    }
    pub(super) fn unregister((hwnd, id): Handle) -> Result {
        if unsafe { UnregisterHotKey(hwnd, id) } == 0 {
            Err(format!(
                "注销快捷键失败：{}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_maps_to_equivalent_native_chords() {
        let default = parse(DEFAULT_SHORTCUT).unwrap();
        assert_eq!(
            default,
            Some(Shortcut {
                mods: SUPER | CONTROL,
                vk: b'D'
            })
        );
    }
    #[test]
    fn empty_disables_and_malformed_chords_are_rejected() {
        assert_eq!(parse("").unwrap(), None);
        for bad in [
            " ",
            "D",
            "Ctrl",
            "Ctrl+",
            "+D",
            "Ctrl+Ctrl+D",
            "Ctrl+Super+Win+D",
            "Ctrl+A+B",
            "Control+F13",
            "Shift+0",
            "Alt+Space",
            "Cmd+Ctrl+D",
            "Control+Super+D",
            "Super+control+d",
            "Super+ D",
            "Super+Super+D",
        ] {
            assert!(validate(bad).is_err(), "{bad}");
        }
        for valid in [
            "Alt+Shift+0",
            "Super+F1",
            "Control+Alt+F12",
            "Super+Control+Alt+Shift+1",
        ] {
            assert!(validate(valid).is_ok(), "{valid}");
        }
    }
}
