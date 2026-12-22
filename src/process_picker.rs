//! アプリを選ぶ画面。
//!
//! 対象アプリ・履歴に残さないアプリの欄の横にある「アプリを選ぶ...」から開く。
//! いま開いているウィンドウを、アプリ（プロセス名）ごとにまとめて一覧にし、選んだアプリの
//! プロセス名を返す。プロセス名が分からないアプリでも、使いたいアプリを開いておけば
//! この一覧で名前を確かめて、そのまま欄に足せる。
//!
//! 一覧に出すのは、見えていて題名のあるウィンドウだけ（ツールウィンドウ・隠れたウィンドウと、
//! このアプリ自身は除く）。管理者として動いているアプリは名前を取れないため出ない
//! （その種類のアプリではキーの置き換えも効かない）。
//!
//! 呼び出し元の画面のスレッドで動き、閉じるまで戻らない（その間、呼び出し元の画面は
//! 操作できない）。まとめ方と並べ方は [`crate::remap_logic::running_apps`] にある。

use std::cell::RefCell;

use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetMessageW,
    GetWindowLongW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsDialogMessageW, IsWindow, IsWindowVisible, PostQuitMessage, SendDlgItemMessageW,
    SetForegroundWindow,
    ShowWindow, TranslateMessage, GWL_EXSTYLE, IDCANCEL, IDOK, MSG, SW_SHOW, WM_CLOSE,
    LB_GETSEL, LB_SETSEL, WM_COMMAND, WM_DPICHANGED, WM_QUIT, WS_EX_TOOLWINDOW,
};

use crate::excel_check;
use crate::remap_logic::{self, RunningApp};
use crate::ui::{self, item, Item, Kind};

const ID_LIST: i32 = 601;
const ID_REFRESH: i32 = 602;
/// 「追加」（Enter と同じ）。
const ID_OK: i32 = IDOK.0;
/// 「キャンセル」（Esc と同じ）。
const ID_CANCEL: i32 = IDCANCEL.0;
/// `LBN_DBLCLK`（一覧の行をダブルクリックした通知コード）。
const LBN_DBLCLK: u32 = 2;

/// 画面の中身の大きさ（96 DPI 基準）。
const CLIENT_W: i32 = 480;
const CLIENT_H: i32 = 422;

const ITEMS: &[Item] = &[
    item(
        700,
        Kind::Note,
        "追加するアプリを選んで「追加」を押します（ダブルクリックでも追加できます。まとめて足すときは Ctrl か Shift を押しながら選びます）。一覧に無いときは、そのアプリを起動してから「一覧を更新」を押します。",
        12,
        10,
        456,
        52,
    ),
    item(ID_LIST, Kind::MultiListBox, "", 12, 66, 456, 262),
    item(
        701,
        Kind::Note,
        "管理者として動いているアプリは、一覧に出ません（そのアプリでは、キーの置き換えや割り当ても効きません）。",
        12,
        336,
        456,
        38,
    ),
    item(ID_REFRESH, Kind::Button, "一覧を更新(&R)", 12, 382, 110, 28),
    item(ID_OK, Kind::DefaultButton, "追加(&A)", 290, 382, 86, 28),
    item(ID_CANCEL, Kind::Button, "キャンセル", 382, 382, 86, 28),
];

/// 開いている間の状態。
struct Context {
    apps: Vec<RunningApp>,
    owner: HWND,
    /// 複数のアプリを選べるか。
    multi: bool,
    chosen: Vec<String>,
    font: windows::Win32::Graphics::Gdi::HFONT,
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// 画面を開き、選ばれたプロセス名（例 `EXCEL.EXE`）を返す。キャンセルなら空。
/// `multi` が `false` なら、1 つ選んでいるときだけ「追加」を押せる。
///
/// 戻ったとき、呼び出し元の画面が閉じられている（アプリの終了など）ことがある。
/// 呼び出し元は `IsWindow` で確かめてから欄を書き換える。
pub unsafe fn choose(owner: HWND, multi: bool) -> Vec<String> {
    if CONTEXT.with(|c| c.borrow().is_some()) {
        return Vec::new();
    }
    let Some(hwnd) = ui::create_owned_window(
        w!("AtaiPasteProcessPicker"),
        Some(wnd_proc),
        "アプリを選ぶ",
        owner,
    ) else {
        return Vec::new();
    };
    let dpi = ui::fit_dpi(GetDpiForWindow(hwnd), CLIENT_W, CLIENT_H);
    let font = ui::create_ui_font(dpi);
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            apps: Vec::new(),
            owner,
            multi,
            chosen: Vec::new(),
            font,
        })
    });
    ui::create_controls(hwnd, ITEMS, font);
    fill_list(hwnd);
    ui::place_window(hwnd, dpi, CLIENT_W, CLIENT_H);
    ui::layout(hwnd, ITEMS, dpi);

    let _ = EnableWindow(owner, false);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    focus_list(hwnd);

    // 閉じるまでここでメッセージを回す。WM_QUIT を取り出したら、置き直して元のループに任せる。
    let mut msg = MSG::default();
    while IsWindow(hwnd).as_bool() {
        let ret = GetMessageW(&mut msg, None, 0, 0);
        if ret.0 <= 0 {
            if msg.message == WM_QUIT {
                PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }
        if IsDialogMessageW(hwnd, &msg).as_bool() {
            continue;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    if IsWindow(hwnd).as_bool() {
        let _ = EnableWindow(owner, true);
        let _ = DestroyWindow(hwnd);
    }
    let Some(context) = CONTEXT.with(|c| c.borrow_mut().take()) else {
        return Vec::new();
    };
    let _ = DeleteObject(context.font);
    context.chosen
}

/// 開いているウィンドウを集めて一覧に入れる（前に選んでいたアプリがあれば選び直す）。
unsafe fn fill_list(hwnd: HWND) {
    let previous = selected_names(hwnd);
    let apps = running_apps();
    let empty = apps.is_empty();
    let rows: Vec<String> = if empty {
        // 1 つも無いことを一覧に出す（選べないよう、一覧ごと使えなくする）。
        vec!["開いているアプリがありません".to_string()]
    } else {
        apps.iter().map(remap_logic::running_app_row).collect()
    };
    ui::set_list_items(hwnd, ID_LIST, &rows, None);
    let mut selected: Vec<usize> = apps
        .iter()
        .enumerate()
        .filter(|(_, app)| previous.contains(&app.name))
        .map(|(i, _)| i)
        .collect();
    if selected.is_empty() && !empty {
        selected.push(0);
    }
    for index in selected {
        SendDlgItemMessageW(hwnd, ID_LIST, LB_SETSEL, WPARAM(1), LPARAM(index as isize));
    }
    ui::fit_list_width(hwnd, ID_LIST, &rows);
    ui::set_enabled(hwnd, ID_LIST, !empty);
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().as_mut() {
            context.apps = apps;
        }
    });
    update_ok(hwnd);
}

/// 「追加」は、足せる数だけ選んでいるときに押せるようにする。
unsafe fn update_ok(hwnd: HWND) {
    let count = selected_names(hwnd).len();
    let multi = CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|context| context.multi));
    ui::set_enabled(hwnd, ID_OK, count == 1 || (multi && count > 1));
}

/// 一覧に移る（選べるアプリが無ければ「一覧を更新」へ）。
unsafe fn focus_list(hwnd: HWND) {
    let empty = CONTEXT.with(|c| c.borrow().as_ref().is_none_or(|context| context.apps.is_empty()));
    ui::focus(hwnd, if empty { ID_REFRESH } else { ID_LIST });
}

/// 一覧で選んでいるアプリのプロセス名（上から順）。
unsafe fn selected_names(hwnd: HWND) -> Vec<String> {
    CONTEXT.with(|c| {
        let apps: Vec<String> = c
            .borrow()
            .as_ref()
            .map(|context| context.apps.iter().map(|a| a.name.clone()).collect())
            .unwrap_or_default();
        apps.into_iter()
            .enumerate()
            .filter(|(i, _)| {
                SendDlgItemMessageW(hwnd, ID_LIST, LB_GETSEL, WPARAM(*i), LPARAM(0)).0 > 0
            })
            .map(|(_, name)| name)
            .collect()
    })
}

/// いま開いているアプリ（見えていて題名のあるウィンドウを、アプリごとにまとめたもの）。
unsafe fn running_apps() -> Vec<RunningApp> {
    let mut windows: Vec<HWND> = Vec::new();
    let _ = EnumWindows(
        Some(collect_window),
        LPARAM(&mut windows as *mut Vec<HWND> as isize),
    );
    let own = GetCurrentProcessId();
    let mut found: Vec<(String, String)> = Vec::new();
    for hwnd in windows {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own {
            continue;
        }
        let Some(name) = excel_check::process_name_of_window(hwnd) else {
            continue;
        };
        found.push((name, window_title(hwnd)));
    }
    remap_logic::running_apps(found.iter().map(|(n, t)| (n.as_str(), t.as_str())))
}

/// `EnumWindows` の呼び出し先。一覧に出すウィンドウを集める（手前から順に届く）。
unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let windows = &mut *(lparam.0 as *mut Vec<HWND>);
    if is_listed_window(hwnd) {
        windows.push(hwnd);
    }
    BOOL(1)
}

/// 一覧に出すウィンドウか（見えていて、題名があり、ツールウィンドウでなく、隠されていない）。
unsafe fn is_listed_window(hwnd: HWND) -> bool {
    if !IsWindowVisible(hwnd).as_bool() || GetWindowTextLengthW(hwnd) == 0 {
        return false;
    }
    if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    // ストアアプリなどは、見えていない間も「見えている」ウィンドウを持っていることがある。
    let mut cloaked = 0u32;
    let hidden = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut core::ffi::c_void,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0;
    !hidden
}

/// ウィンドウの題名。
unsafe fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// 選んだアプリを結果にして閉じる。
unsafe fn accept(hwnd: HWND) {
    let names = selected_names(hwnd);
    let multi = CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|context| context.multi));
    if names.is_empty() || (!multi && names.len() > 1) {
        return;
    }
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().as_mut() {
            context.chosen = names;
        }
    });
    close(hwnd);
}

/// 閉じる。持ち主の画面を先に使えるようにしておく（そうしないと、ほかのアプリが手前に出る）。
unsafe fn close(hwnd: HWND) {
    let owner = CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.owner));
    if let Some(owner) = owner {
        let _ = EnableWindow(owner, true);
    }
    let _ = DestroyWindow(hwnd);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match (id, code) {
                (ID_LIST, ui::LBN_SELCHANGE) => update_ok(hwnd),
                (ID_LIST, LBN_DBLCLK) => accept(hwnd),
                (ID_OK, ui::BN_CLICKED) => accept(hwnd),
                (ID_CANCEL, ui::BN_CLICKED) => close(hwnd),
                (ID_REFRESH, ui::BN_CLICKED) => fill_list(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            close(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let old = CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.font));
            let font = ui::on_dpi_changed(hwnd, ITEMS, wparam, lparam, old.unwrap_or_default());
            CONTEXT.with(|c| {
                if let Some(context) = c.borrow_mut().as_mut() {
                    context.font = font;
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
