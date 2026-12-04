//! マウスの操作と、マクロのキーの押し下げ・離しを送る（[`crate::macro_exec`] が使う）。
//!
//! 送る入力にはすべて [`EXTRA_INFO_SIGNATURE`] を `dwExtraInfo` として付け、キーボード・
//! マウスのフックが自分の送った入力を無視できるようにする。
//!
//! このアプリは DPI を「モニターごと（PerMonitorV2）」に扱うので、位置はすべて物理ピクセル
//! （すべてのモニターを合わせた仮想画面の位置）で扱う。
//!
//! [`crate::sendinput`] のキーの送り方は「組み合わせを押して離す」までを 1 度に送るものなので、
//! 押したままにしたり、クリックの間だけ修飾キーを押しておいたりするための、押す・離すを別々に
//! 送るものをここに置く。

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowRect, SetCursorPos,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, XBUTTON1,
    XBUTTON2,
};

use crate::macros::{self, MouseButton};
use crate::remap_logic::{self, Hotkey};
use crate::sendinput::EXTRA_INFO_SIGNATURE;

/// 今のマウスの位置。調べられなければ `None`。
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok()?;
    Some((point.x, point.y))
}

/// マウスを動かす。仮想画面（すべてのモニター）の外へは出さない。
pub fn set_cursor_pos(x: i32, y: i32) {
    let (x, y) = clamp_to_screen((x, y));
    if let Err(e) = unsafe { SetCursorPos(x, y) } {
        log::warn!("マウスを ({x}, {y}) へ動かせませんでした: {e}");
    }
}

/// 位置を、仮想画面（すべてのモニターを囲む四角）の中に収める。
pub fn clamp_to_screen(point: (i32, i32)) -> (i32, i32) {
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    macros::clamp_point(point, left, top, width, height)
}

/// 前面のウィンドウの左上（画面の位置）。前面のウィンドウが無ければ `None`。
///
/// Windows 10/11 の `GetWindowRect` は、見えない枠（サイズを変えるためのつかみ代。数ピクセル）を
/// 含んだ四角を返すので、見た目の左上より左上にずれる。そこで、見た目どおりの枠
/// （`DWMWA_EXTENDED_FRAME_BOUNDS`）を先に使い、調べられないときだけ `GetWindowRect` を使う。
/// 前者は DPI に左右されない物理ピクセルで返り、このアプリの扱う位置と同じ。
pub fn foreground_window_origin() -> Option<(i32, i32)> {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut rect = RECT::default();
        let visible = DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        );
        if visible.is_ok() && rect.right > rect.left {
            return Some((rect.left, rect.top));
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        Some((rect.left, rect.top))
    }
}

/// ダブルクリックと認められる、クリックの間隔（ミリ秒。Windows の設定）。
pub fn double_click_time() -> u32 {
    unsafe { GetDoubleClickTime() }
}

/// マウスのボタンを押す。
pub fn button_down(button: MouseButton) {
    send(&[button_input(button, false)]);
}

/// マウスのボタンを離す。
pub fn button_up(button: MouseButton) {
    send(&[button_input(button, true)]);
}

/// マウスのボタンを押して、すぐ離す（1 回の呼び出しで送る）。
pub fn button_tap(button: MouseButton) {
    send(&[button_input(button, false), button_input(button, true)]);
}

/// ホイールを `amount` 目盛り回す（正は上・奥へ、負は下・手前へ）。
pub fn wheel(amount: i32) {
    let inputs: Vec<INPUT> = macros::wheel_deltas(amount)
        .into_iter()
        // mouseData は符号付きの量を、そのままのビットで入れる。
        .map(|delta| mouse_input(MOUSEEVENTF_WHEEL, delta as u32))
        .collect();
    send(&inputs);
}

/// 修飾キー（`mods` の Ctrl・Shift・Alt・Win。`vk` は見ない）の仮想キーコード。押す順。
pub fn modifier_vks(mods: &Hotkey) -> Vec<u16> {
    let mut vks = Vec::new();
    if mods.ctrl {
        vks.push(VK_CONTROL.0);
    }
    if mods.shift {
        vks.push(VK_SHIFT.0);
    }
    if mods.alt {
        vks.push(VK_MENU.0);
    }
    if mods.win {
        vks.push(VK_LWIN.0);
    }
    vks
}

/// 修飾キーを押す。
pub fn modifiers_down(mods: &Hotkey) {
    keys_down(&modifier_vks(mods));
}

/// 修飾キーを離す（押したのと逆の順に）。
pub fn modifiers_up(mods: &Hotkey) {
    keys_up(&modifier_vks(mods));
}

/// キーを順に押す（離さない）。
pub fn keys_down(vks: &[u16]) {
    let inputs: Vec<INPUT> = vks.iter().map(|vk| key_input(*vk, false)).collect();
    send(&inputs);
}

/// キーを、並びと逆の順に離す。
pub fn keys_up(vks: &[u16]) {
    let inputs: Vec<INPUT> = vks.iter().rev().map(|vk| key_input(*vk, true)).collect();
    send(&inputs);
}

/// キーを順に押し、逆の順に離す（1 回の呼び出しで送る）。
pub fn keys_tap(vks: &[u16]) {
    let mut inputs: Vec<INPUT> = vks.iter().map(|vk| key_input(*vk, false)).collect();
    inputs.extend(vks.iter().rev().map(|vk| key_input(*vk, true)));
    send(&inputs);
}

/// マウスのボタンの入力を作る。横のボタンは、どちらかを `mouseData` で伝える。
fn button_input(button: MouseButton, up: bool) -> INPUT {
    let (down_flag, up_flag, data) = match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        MouseButton::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
        MouseButton::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
    };
    mouse_input(if up { up_flag } else { down_flag }, data)
}

/// 今のマウスの位置での、マウスの入力を作る（位置は動かさない）。
fn mouse_input(flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: EXTRA_INFO_SIGNATURE,
            },
        },
    }
}

/// キーの押し下げ・離しの入力を作る。矢印や右の Ctrl などには拡張キーの印を付ける。
fn key_input(vk: u16, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if remap_logic::is_extended_key(u32::from(vk)) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                // スキャンコードを見るアプリ（リモートデスクトップ・仮想マシンなど）にも届くように。
                wScan: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: EXTRA_INFO_SIGNATURE,
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    if inputs.is_empty() {
        return;
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if (sent as usize) < inputs.len() {
        // 管理者として実行しているアプリが前面にあるときなど、Windows が受け付けない。
        log::warn!(
            "マクロ: 入力を送れませんでした（{} 件中 {} 件。前面のアプリ: {}）",
            inputs.len(),
            sent,
            crate::excel_check::foreground_process_name().unwrap_or_else(|| "不明".into())
        );
    }
}
