//! 画面（設定画面・キー割り当て画面）で共通に使う部品。
//!
//! 外部のクレートを足さず、Win32 の標準コントロール（ボタン・エディット・コンボボックス・
//! リストボックス）だけで画面を組み立てるための小さな道具をまとめている。
//!
//! - コントロールの定義（[`Item`]）を表にしておき、[`create_controls`] で作って
//!   [`layout`] で DPI に合わせて並べる。モニター間を移動して DPI が変わったときは
//!   [`on_dpi_changed`] で大きさ・文字・配置を作り直す。
//! - 画面は専用スレッドで動かし、同じ画面を二重に開かないよう [`SingleWindow`] で管理する。
//!   アプリの終了時は [`SingleWindow::close`] で閉じて、スレッドの終わりを待つ。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, GetMonitorInfoW, MonitorFromPoint, COLOR_BTNFACE, HBRUSH,
    HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    CheckDlgButton, InitCommonControlsEx, IsDlgButtonChecked, BST_CHECKED, BST_UNCHECKED,
    ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetCursorPos, GetDlgItem, GetMessageW, GetPropW,
    GetWindowTextLengthW, GetWindowTextW, IsDialogMessageW, LoadIconW, MessageBoxW,
    PostMessageW, RegisterClassW, SendMessageW, SetForegroundWindow, SetPropW, SetWindowPos,
    SetWindowTextW, ShowWindow, TranslateMessage, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_GROUPBOX,
    BS_PUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL,
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, HMENU, LBS_EXTENDEDSEL, LBS_NOTIFY,
    MB_OK, MESSAGEBOX_STYLE, MSG, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_RESTORE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT, WNDCLASSW,
    WNDPROC, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
    WS_CLIPSIBLINGS, WS_TABSTOP, WS_VISIBLE, WS_HSCROLL, WS_VSCROLL,
};

use crate::ime_logic;

/// `SS_CENTERIMAGE`。1 行の文字を縦方向の中央にそろえる（隣の入力欄と高さを合わせる）。
const SS_CENTERIMAGE: u32 = 0x0200;
/// `BN_CLICKED`（ボタンが押された通知コード）。
pub const BN_CLICKED: u32 = 0;
/// `LBN_SELCHANGE`（リストボックスの選択が変わった通知コード）。
pub const LBN_SELCHANGE: u32 = 1;
/// `CBN_SELCHANGE`（コンボボックスの選択が変わった通知コード）。一覧を開いて矢印キーで
/// 動かしている間にも届く。
pub const CBN_SELCHANGE: u32 = 1;
/// `CBN_CLOSEUP`（コンボボックスの一覧が閉じた通知コード）。一覧の外を押して閉じると選択が
/// 元に戻るので、このときにも選択を読み直す。
pub const CBN_CLOSEUP: u32 = 8;
/// `EN_CHANGE`（入力欄の中身が変わった通知コード）。
pub const EN_CHANGE: u32 = 0x0300;

/// リストボックスの中身を入れ直し、`select` の行を選ぶ。
pub unsafe fn set_list_items(hwnd: HWND, id: i32, items: &[String], select: Option<usize>) {
    use windows::Win32::UI::WindowsAndMessaging::{LB_ADDSTRING, LB_RESETCONTENT, LB_SETCURSEL};
    if let Ok(list) = GetDlgItem(hwnd, id) {
        SendMessageW(list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for item in items {
            let text = wide(item);
            SendMessageW(list, LB_ADDSTRING, WPARAM(0), LPARAM(text.as_ptr() as isize));
        }
        let index = select.map(|i| i as isize).unwrap_or(-1);
        SendMessageW(list, LB_SETCURSEL, WPARAM(index as usize), LPARAM(0));
    }
}

/// リストボックスを、いちばん長い行まで横にスクロールできるようにする（スクロールの幅を
/// 設定しない一覧では、横のスクロールバーは出ない）。中身やフォントを変えたあとで呼ぶ。
pub unsafe fn fit_list_width(hwnd: HWND, id: i32, items: &[String]) {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{GetDC, GetTextExtentPoint32W, ReleaseDC, SelectObject, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{LB_SETHORIZONTALEXTENT, WM_GETFONT};
    let Ok(list) = GetDlgItem(hwnd, id) else {
        return;
    };
    let dc = GetDC(list);
    if dc.is_invalid() {
        return;
    }
    let font = SendMessageW(list, WM_GETFONT, WPARAM(0), LPARAM(0));
    let old = (font.0 != 0).then(|| SelectObject(dc, HGDIOBJ(font.0 as *mut core::ffi::c_void)));
    let mut width = 0;
    for item in items {
        let text: Vec<u16> = item.encode_utf16().collect();
        let mut size = SIZE::default();
        if GetTextExtentPoint32W(dc, &text, &mut size).as_bool() {
            width = width.max(size.cx);
        }
    }
    // 右端の文字が枠に触れないように、平均の 2 文字分ほどの余白を足す。
    let mut margin = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &[u16::from(b'0'); 2], &mut margin);
    if let Some(old) = old {
        SelectObject(dc, old);
    }
    ReleaseDC(list, dc);
    let extent = if width > 0 { width + margin.cx } else { 0 };
    SendMessageW(list, LB_SETHORIZONTALEXTENT, WPARAM(extent as usize), LPARAM(0));
}

/// リストボックスの `index` 行目の文字だけを書き換え、その行を選ぶ（ほかの行とスクロールの
/// 位置はそのまま）。
pub unsafe fn set_list_item(hwnd: HWND, id: i32, index: usize, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        LB_DELETESTRING, LB_INSERTSTRING, LB_SETCURSEL,
    };
    if let Ok(list) = GetDlgItem(hwnd, id) {
        let text = wide(text);
        SendMessageW(list, LB_DELETESTRING, WPARAM(index), LPARAM(0));
        SendMessageW(list, LB_INSERTSTRING, WPARAM(index), LPARAM(text.as_ptr() as isize));
        SendMessageW(list, LB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

/// リストボックスで選ばれている行。選ばれていなければ `None`。
pub unsafe fn list_index(hwnd: HWND, id: i32) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::LB_GETCURSEL;
    let index = GetDlgItem(hwnd, id)
        .map(|list| SendMessageW(list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0)
        .unwrap_or(-1);
    usize::try_from(index).ok()
}

/// 取り返しのつかない操作（消す・捨てる・置き換える）の確認。既定のボタンは「いいえ」なので、
/// Enter を続けて押しても実行しない。「はい」なら `true`。
pub unsafe fn ask_danger(owner: HWND, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    };
    let text = wide(text);
    // 持ち主の無い確認は、ほかの画面の後ろに隠れないようにする。
    let front = if owner.is_invalid() {
        MB_SETFOREGROUND | MB_TOPMOST
    } else {
        MESSAGEBOX_STYLE(0)
    };
    MessageBoxW(
        owner,
        PCWSTR(text.as_ptr()),
        w!("アタイの貼り付け"),
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | front,
    ) == IDYES
}

/// ボタンに操作の名前を付けて尋ねる。押したボタンの位置（0 から）を返し、Esc や閉じるボタンなら
/// `None`。`default` は Enter で押すボタンの位置。
///
/// `TaskDialogIndirect` は Common Controls 6（マニフェストで指定）にしか無いので、実行時に
/// 読み込む（マニフェストの無いテスト用の実行ファイルが起動できなくならないように）。
/// 使えないときは、はい・いいえの画面に読み替えて尋ねる（閉じられない画面を作らないように）。
pub unsafe fn ask_choice(owner: HWND, text: &str, buttons: &[&str], default: usize) -> Option<usize> {
    match task_choice(owner, text, buttons, default) {
        Ok(choice) => choice,
        Err(()) => {
            log::warn!("ボタンに名前を付けた確認を出せないため、はい・いいえで尋ねます");
            fallback_choice(owner, text, buttons, default)
        }
    }
}

/// [`ask_choice`] の代わり。ボタンの意味は本文に書き足す。
unsafe fn fallback_choice(owner: HWND, text: &str, buttons: &[&str], default: usize) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDNO, IDYES, MB_DEFBUTTON1, MB_DEFBUTTON2, MB_DEFBUTTON3, MB_ICONQUESTION, MB_YESNO,
        MB_YESNOCANCEL,
    };
    let mut body = text.to_string();
    body.push('\n');
    for (name, label) in ["はい", "いいえ", "キャンセル"].iter().zip(buttons) {
        body.push_str(&format!("\n「{name}」: {label}"));
    }
    let kind = if buttons.len() > 2 { MB_YESNOCANCEL } else { MB_YESNO };
    let default = match default {
        0 => MB_DEFBUTTON1,
        1 => MB_DEFBUTTON2,
        _ => MB_DEFBUTTON3,
    };
    let body = wide(&body);
    let answer = MessageBoxW(
        owner,
        PCWSTR(body.as_ptr()),
        w!("アタイの貼り付け"),
        kind | default | MB_ICONQUESTION,
    );
    match answer {
        IDYES => Some(0),
        IDNO => Some(1),
        _ => (buttons.len() > 2).then_some(2),
    }
}

/// `TaskDialogIndirect` で尋ねる。画面を出せなければ `Err`。
unsafe fn task_choice(
    owner: HWND,
    text: &str,
    buttons: &[&str],
    default: usize,
) -> Result<Option<usize>, ()> {
    use windows::core::{s, HRESULT};
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
    };
    type TaskDialogFn = unsafe extern "system" fn(
        *const TASKDIALOGCONFIG,
        *mut i32,
        *mut i32,
        *mut BOOL,
    ) -> HRESULT;
    // IDCANCEL などと重ならない番号を付ける。
    const FIRST_ID: i32 = 100;

    let library = LoadLibraryW(w!("comctl32.dll")).map_err(|_| ())?;
    let proc = GetProcAddress(library, s!("TaskDialogIndirect")).ok_or(())?;
    let task_dialog: TaskDialogFn = std::mem::transmute(proc);

    let title = wide("アタイの貼り付け");
    let text = wide(text);
    let labels: Vec<Vec<u16>> = buttons.iter().map(|label| wide(label)).collect();
    let items: Vec<TASKDIALOG_BUTTON> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| TASKDIALOG_BUTTON {
            nButtonID: FIRST_ID + i as i32,
            pszButtonText: PCWSTR(label.as_ptr()),
        })
        .collect();
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: items.len() as u32,
        pButtons: items.as_ptr(),
        nDefaultButton: FIRST_ID + default as i32,
        ..Default::default()
    };
    let mut pressed = 0;
    task_dialog(&config, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut())
        .ok()
        .map_err(|_| ())?;
    Ok(usize::try_from(pressed - FIRST_ID)
        .ok()
        .filter(|&index| index < buttons.len()))
}

/// アプリの終了時に、画面を「保存せず・確かめずに」閉じさせるメッセージ。
/// 各画面のウィンドウプロシージャで `DestroyWindow` する。
pub const WM_APP_FORCE_CLOSE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 50;

/// 画面の枠の形（タイトルバー・閉じるボタン・最小化ボタン。大きさは変えられない）。
const WINDOW_STYLE_FRAME: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

/// コントロールの種類。
#[derive(Clone, Copy)]
pub enum Kind {
    Group,
    Label,
    /// 折り返して何行かで表示する説明文。
    Note,
    Check,
    Combo,
    Edit,
    NumberEdit,
    MultiEdit,
    ListBox,
    /// 複数の行を選べる一覧（Ctrl・Shift と組み合わせる）。
    MultiListBox,
    Button,
    DefaultButton,
    /// ページを切り替えるタブ（見出しの並びだけを使い、中身は同じ画面の上に出し分ける）。
    Tabs,
}

/// 1 つのコントロールの定義。位置と大きさは 96 DPI 基準で、表示時に DPI に合わせて拡大する。
#[derive(Clone, Copy)]
pub struct Item {
    pub id: i32,
    pub kind: Kind,
    pub text: &'static str,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub const fn item(id: i32, kind: Kind, text: &'static str, x: i32, y: i32, w: i32, h: i32) -> Item {
    Item { id, kind, text, x, y, w, h }
}

/// 同時に 1 つしか開かない画面の管理（開いている画面と、そのスレッド）。
pub struct SingleWindow {
    window: AtomicIsize,
    running: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl SingleWindow {
    pub const fn new() -> SingleWindow {
        SingleWindow {
            window: AtomicIsize::new(0),
            running: AtomicBool::new(false),
            thread: Mutex::new(None),
        }
    }

    /// 画面のスレッドを始める。すでに開いていれば手前に出すだけ。
    /// `run` は画面を作ってメッセージループを回し、閉じたら戻る関数。
    pub fn open(&'static self, run: impl FnOnce() + Send + 'static) {
        // 別のスレッド（トレイと、履歴の一覧の「定型文の編集...」など）からほぼ同時に開かれても
        // 二つ開かないよう、先にロックを取り、そのうえで「開いていない → 開いている」への切り替えを
        // 一度に行う。切り替えられなければ、もう開いているので手前に出すだけ。
        let mut slot = self.thread.lock().unwrap_or_else(|p| p.into_inner());
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            drop(slot);
            let window = self.window.load(Ordering::SeqCst);
            if window != 0 {
                unsafe {
                    let hwnd = HWND(window as *mut core::ffi::c_void);
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            return;
        }
        // 前回開いたときのスレッドは終わっているので、片付けてから新しく作る。
        if let Some(previous) = slot.take() {
            let _ = previous.join();
        }
        *slot = Some(std::thread::spawn(move || {
            run();
            self.window.store(0, Ordering::SeqCst);
            self.running.store(false, Ordering::SeqCst);
        }));
    }

    /// 画面が開いている（開いている途中・閉じている途中を含む）か。
    pub fn is_open(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 作った画面を知らせる（手前に出す・閉じるときの宛先）。閉じたら `HWND::default()`。
    pub fn set_window(&self, hwnd: HWND) {
        self.window.store(hwnd.0 as isize, Ordering::SeqCst);
    }

    /// 開いている画面にメッセージを送る（開いていなければ何もしない）。
    pub fn post(&self, msg: u32) {
        let window = self.window.load(Ordering::SeqCst);
        if window != 0 {
            unsafe {
                let _ = PostMessageW(HWND(window as *mut core::ffi::c_void), msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// 開いていれば閉じ（保存はしない。変更の有無も確かめない）、スレッドが終わるのを待つ。
    /// アプリの終了時に呼ぶ。
    ///
    /// 画面ができる前（作っている途中や、作れずにメッセージを出している間）だと閉じる宛先が
    /// 無いので、少し待ちながら送り直す。それでも終わらなければ、待たずに戻る
    /// （アプリの終了でスレッドも終わる）。
    pub fn close(&self) {
        let handle = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some(handle) = handle else {
            return;
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut posted_to = 0isize;
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            let window = self.window.load(Ordering::SeqCst);
            if window != 0 && window != posted_to {
                unsafe {
                    let _ = PostMessageW(
                        HWND(window as *mut core::ffi::c_void),
                        WM_APP_FORCE_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                posted_to = window;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if handle.is_finished() {
            let _ = handle.join();
        } else {
            log::warn!("画面のスレッドが終わらないため、待たずに終了します");
        }
    }
}

/// 標準コントロールを Windows のテーマ（Common Controls v6）で描くために読み込む。
pub unsafe fn init_common_controls() {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES | ICC_TAB_CLASSES,
    };
    let _ = InitCommonControlsEx(&icc);
}

/// 画面のウィンドウを作る（まだ表示しない。大きさと位置は DPI が分かってから
/// [`place_window`] で決める）。
pub unsafe fn create_top_window(class_name: PCWSTR, wnd_proc: WNDPROC, title: &str) -> Option<HWND> {
    create_owned_window(class_name, wnd_proc, title, HWND::default())
}

/// [`create_top_window`] の、持ち主（`owner`）のある版。持ち主の手前に表示され、
/// 持ち主を閉じると一緒に閉じる。
pub unsafe fn create_owned_window(
    class_name: PCWSTR,
    wnd_proc: WNDPROC,
    title: &str,
    owner: HWND,
) -> Option<HWND> {
    let instance = GetModuleHandleW(None).ok()?;
    let class = WNDCLASSW {
        lpfnWndProc: wnd_proc,
        hInstance: instance.into(),
        lpszClassName: class_name,
        // 実行ファイルに埋め込んだアプリのアイコン（app.rc の "app"）。
        hIcon: LoadIconW(instance, w!("app")).unwrap_or_default(),
        hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut core::ffi::c_void),
        ..Default::default()
    };
    // 2 回目以降に開いたときは登録済みで失敗するが、そのまま使えるので結果は見ない。
    RegisterClassW(&class);

    let title = wide(title);
    // 置き場所は表示したいモニターの左上にしておく（そのモニターの DPI を得るため）。
    let work = cursor_work_area();
    CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        class_name,
        PCWSTR(title.as_ptr()),
        // 持ち主のある画面（持ち主を操作できなくして出す画面）には、最小化ボタンを付けない
        // （最小化すると、持ち主が固まったように見える）。
        if owner.is_invalid() {
            WINDOW_STYLE_FRAME
        } else {
            WINDOW_STYLE(WINDOW_STYLE_FRAME.0 & !WS_MINIMIZEBOX.0)
        },
        work.left,
        work.top,
        100,
        100,
        owner,
        None,
        instance,
        None,
    )
    .ok()
}

/// メッセージループを回す（画面が閉じるまで戻らない）。Tab での移動、Enter で既定のボタン、
/// Esc でキャンセルを、ダイアログと同じように扱う。タブのある画面では、Ctrl+Tab と
/// Ctrl+Shift+Tab でタブを切り替える。
pub unsafe fn run_message_loop(hwnd: HWND) {
    let mut msg = MSG::default();
    loop {
        let ret = GetMessageW(&mut msg, None, 0, 0);
        if ret.0 <= 0 {
            break;
        }
        if switch_tab_by_key(hwnd, &msg) || IsDialogMessageW(hwnd, &msg).as_bool() {
            continue;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

/// Ctrl+Tab・Ctrl+Shift+Tab なら、画面のタブを次・前に切り替えて `true` を返す。タブの無い画面と
/// ほかのキーでは何もしない。
unsafe fn switch_tab_by_key(hwnd: HWND, msg: &MSG) -> bool {
    use windows::Win32::UI::Controls::{NMHDR, TCM_GETITEMCOUNT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT, VK_TAB,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetDlgCtrlID, IsChild, WM_KEYDOWN, WM_NOTIFY,
    };
    let down = |vk: u16| GetKeyState(i32::from(vk)) < 0;
    if msg.message != WM_KEYDOWN
        || msg.wParam.0 != usize::from(VK_TAB.0)
        || !down(VK_CONTROL.0)
        || down(VK_MENU.0)
        || (msg.hwnd != hwnd && !IsChild(hwnd, msg.hwnd).as_bool())
    {
        return false;
    }
    let Ok(tabs) = FindWindowExW(hwnd, HWND::default(), w!("SysTabControl32"), PCWSTR::null())
    else {
        return false;
    };
    let count = SendMessageW(tabs, TCM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0.max(0) as usize;
    if count == 0 {
        return false;
    }
    let id = GetDlgCtrlID(tabs);
    let step = if down(VK_SHIFT.0) { count - 1 } else { 1 };
    // 今いる欄は隠れるので、先にタブへ移しておく。
    let _ = SetFocus(tabs);
    set_tab_index(hwnd, id, (tab_index(hwnd, id) + step) % count);
    // TCM_SETCURSEL では通知が届かないので、クリックで切り替えたときと同じ通知を送る。
    let header = NMHDR { hwndFrom: tabs, idFrom: id as usize, code: TCN_SELCHANGE };
    SendMessageW(
        hwnd,
        WM_NOTIFY,
        WPARAM(id as usize),
        LPARAM(&header as *const NMHDR as isize),
    );
    true
}

/// マウスカーソルのあるモニター（トレイメニューを開いたモニター）の作業領域。
pub unsafe fn cursor_work_area() -> RECT {
    let mut point = POINT::default();
    let _ = GetCursorPos(&mut point);
    work_area_at(point)
}

/// `point` のあるモニター（無ければいちばん近いモニター）の作業領域。
unsafe fn work_area_at(point: POINT) -> RECT {
    let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1024,
            bottom: 768,
        }
    }
}

/// [`place_window`] で決めた中身の大きさ（96 DPI 基準）を、画面に覚えておくときの名前。
const PROP_CLIENT_W: PCWSTR = w!("AtaiPasteClientW");
const PROP_CLIENT_H: PCWSTR = w!("AtaiPasteClientH");

/// 画面の枠（タイトルバーを含む）の幅と高さの合計。
unsafe fn frame_size(dpi: u32) -> (i32, i32) {
    let mut frame = RECT::default();
    let _ = AdjustWindowRectExForDpi(
        &mut frame,
        WINDOW_STYLE_FRAME,
        false,
        WINDOW_EX_STYLE::default(),
        dpi,
    );
    (frame.right - frame.left, frame.bottom - frame.top)
}

/// 画面の大きさ（中身が 96 DPI 基準で `client_w` × `client_h`）を DPI に合わせて決め、
/// 作業領域の中央に置く。
pub unsafe fn place_window(hwnd: HWND, dpi: u32, client_w: i32, client_h: i32) {
    // 別の DPI のモニターへ移ったときに大きさを決め直せるよう、中身の大きさを覚えておく。
    let _ = SetPropW(hwnd, PROP_CLIENT_W, HANDLE(client_w as isize as *mut core::ffi::c_void));
    let _ = SetPropW(hwnd, PROP_CLIENT_H, HANDLE(client_h as isize as *mut core::ffi::c_void));
    // 枠の太さは、`dpi` を小さくしていても（[`fit_dpi`]）、モニターの DPI で決まる。
    let (frame_w, frame_h) = frame_size(GetDpiForWindow(hwnd));
    let width = scale(client_w, dpi) + frame_w;
    let height = scale(client_h, dpi) + frame_h;
    let work = cursor_work_area();
    let x = work.left + ((work.right - work.left - width) / 2).max(0);
    let y = work.top + ((work.bottom - work.top - height) / 2).max(0);
    let _ = SetWindowPos(hwnd, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
}

/// 画面が作業領域に収まらないとき（小さい画面で表示の拡大率が大きいとき）は、収まる DPI まで
/// 小さくして返す。返した値でフォントを作り、[`place_window`] と [`layout`] に渡す。
pub unsafe fn fit_dpi(dpi: u32, client_w: i32, client_h: i32) -> u32 {
    fit_dpi_in(cursor_work_area(), dpi, client_w, client_h)
}

/// [`fit_dpi`] の、収める作業領域を指定する版。
unsafe fn fit_dpi_in(work: RECT, dpi: u32, client_w: i32, client_h: i32) -> u32 {
    let (frame_w, frame_h) = frame_size(dpi);
    let room_w = work.right - work.left - frame_w;
    let room_h = work.bottom - work.top - frame_h;
    let shrink = |dpi: u32, need: i32, room: i32| {
        if need > room && room > 0 {
            (i64::from(dpi) * i64::from(room) / i64::from(need)) as u32
        } else {
            dpi
        }
    };
    let fitted = shrink(dpi, scale(client_w, dpi), room_w);
    let fitted = shrink(fitted, scale(client_h, fitted), room_h);
    // 文字が読めなくなるほどは小さくしない。
    fitted.max(72.min(dpi))
}

/// 96 DPI 基準の長さを実際の DPI に合わせる。
pub fn scale(value: i32, dpi: u32) -> i32 {
    ime_logic::scale_for_dpi(value, dpi)
}

/// 画面の文字に使うフォント（Windows の「メッセージ」のフォントを DPI に合わせて作る）。
pub unsafe fn create_ui_font(dpi: u32) -> HFONT {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let ok = SystemParametersInfoForDpi(
        SPI_GETNONCLIENTMETRICS.0,
        metrics.cbSize,
        Some(&mut metrics as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void),
        0,
        dpi,
    )
    .is_ok();
    if ok {
        CreateFontIndirectW(&metrics.lfMessageFont)
    } else {
        HFONT::default()
    }
}

/// コントロールを作る（位置は [`layout`] で決める）。
pub unsafe fn create_controls(hwnd: HWND, items: &[Item], font: HFONT) {
    let instance = GetModuleHandleW(None).unwrap_or_default();
    for item in items {
        let (class, style, ex_style) = match item.kind {
            Kind::Group => (w!("BUTTON"), BS_GROUPBOX as u32, 0),
            Kind::Label => (w!("STATIC"), SS_CENTERIMAGE, 0),
            Kind::Note => (w!("STATIC"), 0, 0),
            Kind::Check => (w!("BUTTON"), BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 0),
            Kind::Combo => (
                w!("COMBOBOX"),
                CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                0,
            ),
            Kind::Edit => (
                w!("EDIT"),
                ES_AUTOHSCROLL as u32 | WS_TABSTOP.0,
                WS_EX_CLIENTEDGE.0,
            ),
            Kind::NumberEdit => (
                w!("EDIT"),
                ES_AUTOHSCROLL as u32 | ES_NUMBER as u32 | WS_TABSTOP.0,
                WS_EX_CLIENTEDGE.0,
            ),
            Kind::MultiEdit => (
                w!("EDIT"),
                ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_WANTRETURN as u32
                    | WS_VSCROLL.0
                    | WS_TABSTOP.0,
                WS_EX_CLIENTEDGE.0,
            ),
            Kind::ListBox => (
                w!("LISTBOX"),
                LBS_NOTIFY as u32 | WS_VSCROLL.0 | WS_HSCROLL.0 | WS_TABSTOP.0,
                WS_EX_CLIENTEDGE.0,
            ),
            Kind::MultiListBox => (
                w!("LISTBOX"),
                LBS_NOTIFY as u32 | LBS_EXTENDEDSEL as u32 | WS_VSCROLL.0 | WS_HSCROLL.0 | WS_TABSTOP.0,
                WS_EX_CLIENTEDGE.0,
            ),
            Kind::Tabs => (w!("SysTabControl32"), WS_TABSTOP.0 | WS_CLIPSIBLINGS.0, 0),
            Kind::Button => (w!("BUTTON"), BS_PUSHBUTTON as u32 | WS_TABSTOP.0, 0),
            Kind::DefaultButton => (w!("BUTTON"), BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0, 0),
        };
        let text = wide(item.text);
        let control = CreateWindowExW(
            WINDOW_EX_STYLE(ex_style),
            class,
            PCWSTR(text.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
            0,
            0,
            0,
            0,
            hwnd,
            HMENU(item.id as isize as *mut core::ffi::c_void),
            instance,
            None,
        );
        if let Ok(control) = control {
            if !font.is_invalid() {
                SendMessageW(control, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
    }
}

/// コントロールを DPI に合わせた位置と大きさに置く。
pub unsafe fn layout(hwnd: HWND, items: &[Item], dpi: u32) {
    for item in items {
        if let Ok(control) = GetDlgItem(hwnd, item.id) {
            let _ = SetWindowPos(
                control,
                None,
                scale(item.x, dpi),
                scale(item.y, dpi),
                scale(item.w, dpi),
                scale(item.h, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// 別の DPI のモニターへ移ったとき（`WM_DPICHANGED`）の処理。勧められた大きさに合わせ、
/// 新しいフォントを作ってコントロールの文字と配置を作り直す。古いフォントは削除し、
/// 新しいフォントを返す（呼び出し側で持っておき、閉じるときに削除する）。
pub unsafe fn on_dpi_changed(
    hwnd: HWND,
    items: &[Item],
    wparam: WPARAM,
    lparam: LPARAM,
    old_font: HFONT,
) -> HFONT {
    let dpi = (wparam.0 & 0xFFFF) as u32;
    let suggested = *(lparam.0 as *const RECT);
    let mut left = suggested.left;
    let mut width = suggested.right - suggested.left;
    let mut height = suggested.bottom - suggested.top;
    let mut dpi = dpi;
    let client_w = GetPropW(hwnd, PROP_CLIENT_W).0 as isize as i32;
    let client_h = GetPropW(hwnd, PROP_CLIENT_H).0 as isize as i32;
    if client_w > 0 && client_h > 0 {
        // 勧められた大きさは今の大きさを拡大・縮小したものなので、作業領域に収めるために小さく
        // していた（[`fit_dpi`]）ときは合わない。移った先に合わせて決め直す。横の中心は
        // 勧められた位置のままにする（ずれると、モニターの境目で行き来を繰り返すことがある）。
        let center = POINT {
            x: (suggested.left + suggested.right) / 2,
            y: (suggested.top + suggested.bottom) / 2,
        };
        let (frame_w, frame_h) = frame_size(dpi);
        dpi = fit_dpi_in(work_area_at(center), dpi, client_w, client_h);
        width = scale(client_w, dpi) + frame_w;
        height = scale(client_h, dpi) + frame_h;
        left = center.x - width / 2;
    }
    let _ = SetWindowPos(
        hwnd,
        None,
        left,
        suggested.top,
        width,
        height,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
    let font = create_ui_font(dpi);
    for item in items {
        if let Ok(control) = GetDlgItem(hwnd, item.id) {
            SendMessageW(control, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
    }
    layout(hwnd, items, dpi);
    if !old_font.is_invalid() {
        let _ = DeleteObject(old_font);
    }
    font
}

/// Shift_JIS（コードページ 932）の文字を読む。読めない並びがあれば `None`。
pub fn decode_shift_jis(bytes: &[u8]) -> Option<String> {
    use windows::Win32::Globalization::{MultiByteToWideChar, MB_ERR_INVALID_CHARS};
    if bytes.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let len = MultiByteToWideChar(932, MB_ERR_INVALID_CHARS, bytes, None);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let written = MultiByteToWideChar(932, MB_ERR_INVALID_CHARS, bytes, Some(&mut buf));
        (written > 0).then(|| String::from_utf16_lossy(&buf[..written as usize]))
    }
}

/// `TCN_SELCHANGE`（タブが切り替わった通知コード。`WM_NOTIFY` で届く）。
pub const TCN_SELCHANGE: u32 = -551i32 as u32;

/// タブに見出しを入れる。
pub unsafe fn add_tabs(hwnd: HWND, id: i32, names: &[&str]) {
    use windows::Win32::UI::Controls::{TCIF_TEXT, TCITEMW, TCM_INSERTITEMW};
    let Ok(tabs) = GetDlgItem(hwnd, id) else {
        return;
    };
    for (i, name) in names.iter().enumerate() {
        let mut text = wide(name);
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: windows::core::PWSTR(text.as_mut_ptr()),
            ..Default::default()
        };
        SendMessageW(tabs, TCM_INSERTITEMW, WPARAM(i), LPARAM(&item as *const TCITEMW as isize));
    }
}

/// すべての見出しが 1 列に収まるようにする（あふれると、右端に送りの矢印が出て最後のタブが隠れる）。
/// 位置と文字の大きさを決めたあとで呼ぶ。
///
/// 実際の幅を測り、あふれるときだけ見出しの左右の余白を詰める。それでも収まらなければ（文字の幅の
/// 広いフォントなど）、幅を等分して、どのタブも必ず選べるようにする。
pub unsafe fn fit_tabs(hwnd: HWND, id: i32) {
    use windows::Win32::UI::Controls::{
        TCM_GETITEMCOUNT, TCM_SETITEMSIZE, TCM_SETPADDING, TCS_FIXEDWIDTH,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowLongW, SetWindowLongW, GWL_STYLE, WM_GETFONT,
    };
    let Ok(tabs) = GetDlgItem(hwnd, id) else {
        return;
    };
    let mut client = RECT::default();
    let count = SendMessageW(tabs, TCM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0 as i32;
    if GetClientRect(tabs, &mut client).is_err() || count <= 0 {
        return;
    }
    // 選ばれている見出しは、左右に少しはみ出して描かれる。
    let room = client.right - client.left - 4;
    let pair = |low: i32, high: i32| LPARAM(((high << 16) | (low & 0xFFFF)) as isize);
    let height = |rect: RECT| (rect.bottom - rect.top).max(1);
    let style = GetWindowLongW(tabs, GWL_STYLE);
    if style as u32 & TCS_FIXEDWIDTH != 0 {
        // 前に等分にした。今の大きさで等分し直す。
        if let Some((_, first)) = tabs_extent(tabs, count) {
            SendMessageW(tabs, TCM_SETITEMSIZE, WPARAM(0), pair(room / count, height(first)));
        }
        return;
    }
    for padding in [None, Some(4), Some(2), Some(0)] {
        if let Some(padding) = padding {
            SendMessageW(tabs, TCM_SETPADDING, WPARAM(0), pair(padding, 3));
            // 余白は、文字を設定し直したときに見出しの幅へ反映される。
            let font = SendMessageW(tabs, WM_GETFONT, WPARAM(0), LPARAM(0));
            SendMessageW(tabs, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        match tabs_extent(tabs, count) {
            Some((extent, _)) if extent > room => {
                log::info!("タブの見出しが収まりません（{extent} / {room} px）");
            }
            _ => return,
        }
    }
    let Some((_, first)) = tabs_extent(tabs, count) else {
        return;
    };
    SetWindowLongW(tabs, GWL_STYLE, style | TCS_FIXEDWIDTH as i32);
    SendMessageW(tabs, TCM_SETITEMSIZE, WPARAM(0), pair(room / count, height(first)));
}

/// 見出しの並びの全体の幅と、最初の見出しの場所。
unsafe fn tabs_extent(tabs: HWND, count: i32) -> Option<(i32, RECT)> {
    use windows::Win32::UI::Controls::TCM_GETITEMRECT;
    let rect = |index: i32| {
        let mut rect = RECT::default();
        let got = SendMessageW(
            tabs,
            TCM_GETITEMRECT,
            WPARAM(index as usize),
            LPARAM(&mut rect as *mut RECT as isize),
        );
        (got.0 != 0).then_some(rect)
    };
    let first = rect(0)?;
    let last = rect(count - 1)?;
    Some((last.right - first.left, first))
}

/// 選ばれているタブ。
pub unsafe fn tab_index(hwnd: HWND, id: i32) -> usize {
    use windows::Win32::UI::Controls::TCM_GETCURSEL;
    GetDlgItem(hwnd, id)
        .map(|tabs| SendMessageW(tabs, TCM_GETCURSEL, WPARAM(0), LPARAM(0)).0)
        .ok()
        .and_then(|i| usize::try_from(i).ok())
        .unwrap_or(0)
}

/// タブを選ぶ（通知は届かないので、呼び出し側でページを出し分ける）。
pub unsafe fn set_tab_index(hwnd: HWND, id: i32, index: usize) {
    use windows::Win32::UI::Controls::TCM_SETCURSEL;
    if let Ok(tabs) = GetDlgItem(hwnd, id) {
        SendMessageW(tabs, TCM_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

/// 入力できるコントロール（チェック・選択・入力欄）の中身を、比べられる 1 つの文字にする。
/// 開いたときと比べて、保存していない変更があるかを調べるのに使う。
pub unsafe fn snapshot(hwnd: HWND, items: &[Item]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for item in items {
        match item.kind {
            Kind::Check => parts.push(u8::from(is_checked(hwnd, item.id)).to_string()),
            Kind::Combo => {
                parts.push(combo_index(hwnd, item.id).map_or(String::new(), |i| i.to_string()))
            }
            Kind::Edit | Kind::NumberEdit | Kind::MultiEdit => parts.push(get_text(hwnd, item.id)),
            _ => {}
        }
    }
    parts.join("\u{1f}")
}

pub unsafe fn add_combo_items<'a>(hwnd: HWND, id: i32, items: impl Iterator<Item = &'a str>) {
    if let Ok(combo) = GetDlgItem(hwnd, id) {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for name in items {
            let text = wide(name);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(text.as_ptr() as isize));
        }
    }
}

pub unsafe fn set_combo_index(hwnd: HWND, id: i32, index: usize) {
    if let Ok(combo) = GetDlgItem(hwnd, id) {
        SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

/// 選ばれている項目の番号。選ばれていなければ `None`。
pub unsafe fn combo_index(hwnd: HWND, id: i32) -> Option<usize> {
    let index = GetDlgItem(hwnd, id)
        .map(|combo| SendMessageW(combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0)
        .unwrap_or(-1);
    usize::try_from(index).ok()
}

pub unsafe fn set_checked(hwnd: HWND, id: i32, checked: bool) {
    let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
    let _ = CheckDlgButton(hwnd, id, state);
}

pub unsafe fn is_checked(hwnd: HWND, id: i32) -> bool {
    IsDlgButtonChecked(hwnd, id) == BST_CHECKED.0
}

pub unsafe fn set_text(hwnd: HWND, id: i32, text: &str) {
    if let Ok(control) = GetDlgItem(hwnd, id) {
        let text = wide(text);
        let _ = SetWindowTextW(control, PCWSTR(text.as_ptr()));
    }
}

pub unsafe fn get_text(hwnd: HWND, id: i32) -> String {
    let Ok(control) = GetDlgItem(hwnd, id) else {
        return String::new();
    };
    let len = GetWindowTextLengthW(control).max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let copied = GetWindowTextW(control, &mut buf).max(0) as usize;
    String::from_utf16_lossy(&buf[..copied.min(len)])
}

/// コントロールを使える・使えない（灰色）にする。
pub unsafe fn set_enabled(hwnd: HWND, id: i32, enabled: bool) {
    if let Ok(control) = GetDlgItem(hwnd, id) {
        let _ = EnableWindow(control, enabled);
    }
}

/// コントロールを表示する・隠す。
pub unsafe fn set_visible(hwnd: HWND, id: i32, visible: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNA};
    if let Ok(control) = GetDlgItem(hwnd, id) {
        let _ = ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE });
    }
}

/// ファイルを選ぶ画面を出す（`save` が真なら保存先を選ぶ）。選ばれなければ `None`。
///
/// `filter` は「表示名\0パターン\0」の並び（例 `"JSON ファイル (*.json)\0*.json\0"`）、
/// `default_ext` は拡張子を書かなかったときに付ける拡張子（`.` なし）。
pub unsafe fn choose_file(
    owner: HWND,
    save: bool,
    filter: &str,
    default_ext: &str,
    default_name: &str,
) -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
        OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    // 選ばれたパスを受け取る場所（長いパスにも足りる大きさ）。
    let mut buffer = vec![0u16; 32 * 1024];
    let name: Vec<u16> = default_name.encode_utf16().collect();
    buffer[..name.len().min(260)].copy_from_slice(&name[..name.len().min(260)]);
    let filter: Vec<u16> = filter.encode_utf16().chain([0, 0]).collect();
    let default_ext = wide(default_ext);
    let mut flags = OFN_NOCHANGEDIR | OFN_HIDEREADONLY | OFN_PATHMUSTEXIST;
    flags |= if save {
        OFN_OVERWRITEPROMPT
    } else {
        OFN_FILEMUSTEXIST
    };
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: PCWSTR(default_ext.as_ptr()),
        Flags: flags,
        ..Default::default()
    };
    let chosen = if save {
        GetSaveFileNameW(&mut ofn)
    } else {
        GetOpenFileNameW(&mut ofn)
    };
    if !chosen.as_bool() {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

pub unsafe fn focus(hwnd: HWND, id: i32) {
    if let Ok(control) = GetDlgItem(hwnd, id) {
        let _ = SetFocus(control);
    }
}

/// 画面を持ち主にしてメッセージを出す（画面の後ろに隠れないように）。
pub unsafe fn show_message(owner: HWND, text: &str, icon: MESSAGEBOX_STYLE) {
    let text = wide(text);
    MessageBoxW(owner, PCWSTR(text.as_ptr()), w!("アタイの貼り付け"), MB_OK | icon);
}

/// 誤りを知らせ、直すべきコントロールへ移る。1 行の入力欄なら、すぐに打ち直せるよう中身を
/// すべて選ぶ（複数行の欄は、続けて打って全部消してしまわないよう選ばない）。
pub unsafe fn report_invalid(hwnd: HWND, id: i32, message: &str) {
    show_message(
        hwnd,
        message,
        windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
    );
    focus(hwnd, id);
    select_all(hwnd, id);
}

/// 1 行の入力欄の中身をすべて選ぶ。ほかのコントロールでは何もしない。
unsafe fn select_all(hwnd: HWND, id: i32) {
    use windows::Win32::UI::Controls::EM_SETSEL;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, DLGC_HASSETSEL, GWL_STYLE, WM_GETDLGCODE,
    };
    let Ok(control) = GetDlgItem(hwnd, id) else {
        return;
    };
    let code = SendMessageW(control, WM_GETDLGCODE, WPARAM(0), LPARAM(0)).0 as u32;
    let multiline = GetWindowLongW(control, GWL_STYLE) as u32 & ES_MULTILINE as u32 != 0;
    if code & DLGC_HASSETSEL != 0 && !multiline {
        SendMessageW(control, EM_SETSEL, WPARAM(0), LPARAM(-1));
    }
}

/// 数を読み、範囲内なら返す。
pub fn parse_in_range(text: &str, min: u64, max: u64) -> Option<u64> {
    text.trim().parse::<u64>().ok().filter(|v| (min..=max).contains(v))
}

/// 文字列を UTF-16 のヌル終端バッファへ変換する。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
