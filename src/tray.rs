//! タスクトレイ制御。
//!
//! タスクトレイのアイコンと、クリックしたときのメニューを受け持つ。外部のクレートは使わず、
//! `Shell_NotifyIconW` とポップアップメニューを直接使う。
//!
//! - アイコンとメニューは専用のスレッド（見えないウィンドウとメッセージループ）で動かす。
//!   メニュー操作は、チャネルでメインスレッドへ [`TrayMessage`] を送るだけで、実際の切り替えや
//!   終了処理はメインスレッドが行う（[`crate::main`]）。
//! - 有効／無効の状態は、メニュー項目のチェックマーク（`MF_CHECKED`）で表す。メニューは
//!   開くたびに今の状態から作り直す。
//! - エクスプローラーが再起動すると、トレイのアイコンは消える。Windows が知らせる
//!   `TaskbarCreated` を受けて、同じアイコン・ツールチップで登録し直す。
//! - お知らせ（[`Menu::notify`]）は、トレイの吹き出し（通知）で出す。
//! - ツールチップには、機能ごとの ON/OFF も出す（メニューを開かなくても分かるように）。
//! - 一時停止している間は、OFF のアイコンにし、ツールチップに「一時停止中」と残り時間を出す。
//!   機能ごとの ON/OFF の項目は、選べないようにする（解除したときに元の状態へ戻すため）。

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, KillTimer, LoadIconW,
    LoadImageW, SetTimer, WM_TIMER,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, MF_CHECKED,
    MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON, SM_CYSMICON,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE,
    WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    WS_POPUP,
};

use crate::ui::wide;
use crate::TrayMessage;

/// ON 時のアイコン（app.rc で埋め込んだリソース名）。
const ICON_ON: PCWSTR = w!("icon_on");
/// OFF 時のアイコン（app.rc で埋め込んだリソース名）。
const ICON_OFF: PCWSTR = w!("icon_off");

/// アプリ名（ツールチップ・メニューの見出し・お知らせの題名に使う）。
const APP_NAME: &str = "アタイの貼り付け";

/// トレイのアイコンからの知らせに使うメッセージ。
const WM_APP_TRAY: u32 = WM_APP + 1;
/// アイコンの登録に失敗したとき、もう一度試すためのタイマーと、その間隔（ミリ秒）。
const TIMER_RETRY_ADD: usize = 1;
const RETRY_ADD_MS: u32 = 3000;
/// トレイのアイコンの番号（このアプリのアイコンは 1 つだけ）。
const ICON_ID: u32 = 1;

// メニュー項目の番号。
const CMD_REMAP: usize = 1;
const CMD_HOTKEYS: usize = 2;
const CMD_HISTORY: usize = 3;
const CMD_IME: usize = 4;
const CMD_RESUME: usize = 5;
const CMD_PAUSE_30: usize = 6;
const CMD_PAUSE_60: usize = 7;
const CMD_PAUSE_MANUAL: usize = 8;
const CMD_SETTINGS: usize = 10;
const CMD_HOTKEY_WINDOW: usize = 11;
const CMD_SNIPPETS: usize = 12;
const CMD_LIST: usize = 13;
const CMD_HISTORY_LIST: usize = 14;
const CMD_STARTUP: usize = 20;
const CMD_UPDATE: usize = 21;
const CMD_HELP: usize = 22;
const CMD_QUIT: usize = 30;

/// アプリ名とバージョンの表示（例: `アタイの貼り付け v1.2.2`）。
///
/// ツールチップとメニュー先頭の見出しの両方に使う。Windows 11 ではトレイのアイコンが
/// 「^」の中に隠れてツールチップを見にくいので、メニューを開けば必ず目に入るようにしている。
fn app_title() -> String {
    format!("{APP_NAME} v{}", env!("CARGO_PKG_VERSION"))
}

/// メニューとアイコンに出す、今の状態。
#[derive(Clone)]
pub struct State {
    /// 値貼り付けのキーの組み合わせ（メニューの文言に使う）。
    pub remap_hotkey: String,
    /// 値貼り付け（キーリマップ）が有効か。アイコンの絵柄もこれで決まる。
    pub remap: bool,
    /// キー割り当てが有効か。
    pub hotkeys: bool,
    /// クリップボードの履歴を記録しているか。
    pub history: bool,
    /// 入力モードの表示が有効か。
    pub ime_indicator: bool,
    /// Windows の起動時（サインイン時）に自動で起動するか。
    pub startup: bool,
    /// 一時停止しているときは、いつまで止めるか。機能ごとの ON/OFF（上の項目）は利用者が選んだ
    /// ままで、一時停止の間だけ止める。
    pub pause: Option<Pause>,
}

impl State {
    /// アイコンを ON の絵柄にするか（値貼り付けが有効で、一時停止していないとき）。
    fn icon_on(&self) -> bool {
        self.remap && self.pause.is_none()
    }

    /// ツールチップの文。`title` はアプリ名（更新の取得中は進捗つき）。
    /// Windows の上限（127 文字）に収まる長さにする。
    fn tooltip(&self, title: &str, now: SystemTime) -> String {
        if let Some(pause) = self.pause {
            return format!("{title}\n{}", pause.status(now));
        }
        let mark = |on: bool| if on { "ON" } else { "OFF" };
        format!(
            "{title}\n値貼り付け: {}\nキー割り当て: {}\n履歴の記録: {}\n入力モードの表示: {}",
            mark(self.remap),
            mark(self.hotkeys),
            mark(self.history),
            mark(self.ime_indicator),
        )
    }
}

/// 一時停止する長さ（メニューで選ぶ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseLength {
    Minutes(u64),
    /// 利用者が解除するまで。
    Manual,
}

/// いつまで一時停止するか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// `until` まで。`length` は選んだ長さ（時計が戻されたときに、これより長く止めない）。
    Until { until: SystemTime, length: Duration },
    /// 利用者が解除するまで。
    Manual,
}

/// 一時停止を続けるか（[`Pause::check`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseCheck {
    Continue(Pause),
    Expired,
}

impl Pause {
    pub fn start(length: PauseLength, now: SystemTime) -> Pause {
        match length {
            PauseLength::Minutes(minutes) => {
                let length = Duration::from_secs(minutes * 60);
                Pause::Until { until: now + length, length }
            }
            PauseLength::Manual => Pause::Manual,
        }
    }

    /// 解除する時刻を過ぎたか確かめる。
    pub fn check(self, now: SystemTime) -> PauseCheck {
        let Pause::Until { until, length } = self else {
            return PauseCheck::Continue(self);
        };
        match until.duration_since(now) {
            Ok(left) if left > length => {
                // 時計が戻された。止める長さが、選んだ長さを超えないようにする。
                PauseCheck::Continue(Pause::Until { until: now + length, length })
            }
            Ok(left) if !left.is_zero() => PauseCheck::Continue(self),
            _ => PauseCheck::Expired,
        }
    }

    /// 残り（分）。利用者が解除するまでなら `None`。解除の時刻を過ぎていても、メインスレッドが
    /// 解除するまでは 1 分とする。
    fn left(self, now: SystemTime) -> Option<u64> {
        match self {
            Pause::Until { until, .. } => Some(minutes_left(until, now).max(1)),
            Pause::Manual => None,
        }
    }

    /// ツールチップに出す文。
    fn status(self, now: SystemTime) -> String {
        match self.left(now) {
            Some(left) => format!("一時停止中（あと {left} 分）"),
            None => "一時停止中（解除するまで）".to_string(),
        }
    }

    /// 解除するメニューの項目の文。
    fn resume_label(self, now: SystemTime) -> String {
        match self.left(now) {
            Some(left) => format!("一時停止を解除（あと {left} 分）(&Z)"),
            None => "一時停止を解除(&Z)".to_string(),
        }
    }

    /// 一時停止を始めたときのお知らせ。
    pub fn started_text(self, now: SystemTime) -> String {
        let until = match self.left(now) {
            Some(left) => format!("{left} 分後に、自動で元に戻ります。"),
            None => "解除するまで止めたままにします。".to_string(),
        };
        format!("一時停止しました。{until}メニューの「一時停止を解除」で、すぐに戻せます。")
    }
}

/// 一時停止を解除するまでの残り（分。端数は切り上げる。過ぎていれば 0）。
fn minutes_left(until: SystemTime, now: SystemTime) -> u64 {
    until
        .duration_since(now)
        .map(|d| d.as_secs().div_ceil(60))
        .unwrap_or(0)
}

/// トレイのスレッドと共有するもの。
struct Shared {
    state: State,
    /// ツールチップの 1 行目（アプリ名。更新の取得中は進捗つき）。
    title: String,
    /// 最後にトレイへ渡した絵柄（ON か）とツールチップ（変わったときだけ渡し直す）。
    shown: Option<(bool, String)>,
}

impl Shared {
    /// 今出すべき絵柄（ON か）とツールチップ。
    fn face(&self) -> (bool, String) {
        (self.state.icon_on(), self.state.tooltip(&self.title, SystemTime::now()))
    }
}

thread_local! {
    /// トレイのスレッドが持つもの（ウィンドウプロシージャから使う）。
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

struct Context {
    tx: Sender<TrayMessage>,
    shared: Arc<Mutex<Shared>>,
    /// エクスプローラーが再起動したことを知らせるメッセージ（`TaskbarCreated`）。
    taskbar_created: u32,
}

/// トレイのアイコン。生きている間だけトレイに表示されるため、呼び出し側で保持し続けること。
pub struct Menu {
    window: AtomicIsize,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl Menu {
    fn hwnd(&self) -> HWND {
        HWND(self.window.load(Ordering::SeqCst) as *mut core::ffi::c_void)
    }

    /// 状態を書き換える（次にメニューを開いたときから表示に出る）。アイコンの絵柄やツールチップが
    /// 変わるときは、それも替える。何も変えずに呼ぶと、一時停止の残り時間だけを出し直す。
    pub fn update(&self, change: impl FnOnce(&mut State)) {
        let changed = {
            let mut shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            change(&mut shared.state);
            shared.shown.as_ref() != Some(&shared.face())
        };
        if changed {
            unsafe { notify_icon(self.hwnd(), NIM_MODIFY, NIF_ICON | NIF_TIP, &self.shared, None) };
        }
    }

    /// ダウンロードの進捗をツールチップに表示する。
    pub fn set_progress(&self, percent: u64) {
        self.set_title(format!("{} - 更新を取得中 {percent}%", app_title()));
    }

    /// ツールチップを通常の表示に戻す。
    pub fn clear_progress(&self) {
        self.set_title(app_title());
    }

    fn set_title(&self, title: String) {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).title = title;
        unsafe { notify_icon(self.hwnd(), NIM_MODIFY, NIF_ICON | NIF_TIP, &self.shared, None) };
    }

    /// トレイの吹き出し（通知）でお知らせを出す。作業を止めないお知らせに使う。
    pub fn notify(&self, text: &str) {
        unsafe { notify_icon(self.hwnd(), NIM_MODIFY, NIF_INFO, &self.shared, Some(text)) };
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        let hwnd = self.hwnd();
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// タスクトレイのアイコンを作り、メニューを使えるようにする。
pub fn build(tx: Sender<TrayMessage>, state: State) -> Result<Menu, String> {
    let shared = Arc::new(Mutex::new(Shared {
        state,
        title: app_title(),
        shown: None,
    }));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
    let thread_shared = Arc::clone(&shared);
    let thread = std::thread::spawn(move || unsafe { thread_main(tx, thread_shared, ready_tx) });
    let window = ready_rx
        .recv()
        .map_err(|_| "トレイのスレッドが始まりませんでした".to_string())??;
    Ok(Menu {
        window: AtomicIsize::new(window),
        shared,
        thread: Some(thread),
    })
}

unsafe fn thread_main(
    tx: Sender<TrayMessage>,
    shared: Arc<Mutex<Shared>>,
    ready: Sender<Result<isize, String>>,
) {
    let instance = match GetModuleHandleW(None) {
        Ok(instance) => instance,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    let class_name = w!("AtaiPasteTray");
    let class = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&class);
    // メッセージ専用ウィンドウには TaskbarCreated が届かないので、見えない普通のウィンドウにする。
    let hwnd = match CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        class_name,
        w!("アタイの貼り付け"),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        instance,
        None,
    ) {
        Ok(hwnd) => hwnd,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            tx,
            shared: Arc::clone(&shared),
            taskbar_created,
        })
    });
    if !notify_icon(hwnd, NIM_ADD, NIF_ICON | NIF_TIP | NIF_MESSAGE, &shared, None) {
        // サインイン直後など、タスクバーがまだ無いことがある。TaskbarCreated が届いたら登録する。
        log::warn!("トレイのアイコンを登録できませんでした（少し待って、もう一度試します）");
        SetTimer(hwnd, TIMER_RETRY_ADD, RETRY_ADD_MS, None);
    }
    let _ = ready.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    CONTEXT.with(|c| c.borrow_mut().take());
}

/// トレイのアイコンを登録・書き換え・削除する。`info` があれば吹き出しを出す。
unsafe fn notify_icon(
    hwnd: HWND,
    message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE,
    flags: NOTIFY_ICON_DATA_FLAGS,
    shared: &Arc<Mutex<Shared>>,
    info: Option<&str>,
) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let (on, tooltip) = {
        let mut shared = shared.lock().unwrap_or_else(|p| p.into_inner());
        let face = shared.face();
        if flags.contains(NIF_ICON | NIF_TIP) {
            shared.shown = Some(face.clone());
        }
        face
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: flags,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: load_icon(on),
        ..Default::default()
    };
    copy_text(&mut data.szTip, &tooltip);
    if let Some(info) = info {
        copy_text(&mut data.szInfo, info);
        copy_text(&mut data.szInfoTitle, APP_NAME);
        data.dwInfoFlags = NIIF_INFO;
    }
    Shell_NotifyIconW(message, &data).as_bool()
}

/// 文字を、終わりの印つきで固定長の欄に写す（入りきらない分は切り捨てる）。
fn copy_text(target: &mut [u16], text: &str) {
    let Some(room) = target.len().checked_sub(1) else {
        return;
    };
    let mut written = 0;
    for unit in text.encode_utf16().take(room) {
        target[written] = unit;
        written += 1;
    }
    // サロゲートペアの前半だけで終わらないようにする。
    if written > 0 && (0xD800..0xDC00).contains(&target[written - 1]) {
        written -= 1;
    }
    target[written] = 0;
}

/// トレイ用のアイコンを、今の画面の拡大率に合った大きさで読む。
unsafe fn load_icon(on: bool) -> HICON {
    let name = if on { ICON_ON } else { ICON_OFF };
    let Ok(instance) = GetModuleHandleW(None) else {
        return HICON::default();
    };
    let handle = LoadImageW(
        instance,
        name,
        IMAGE_ICON,
        GetSystemMetrics(SM_CXSMICON),
        GetSystemMetrics(SM_CYSMICON),
        LR_DEFAULTCOLOR | LR_SHARED,
    );
    match handle {
        Ok(handle) => HICON(handle.0),
        Err(_) => LoadIconW(instance, name).unwrap_or_default(),
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_TRAY => {
            // 左クリックでも右クリックでもメニューを出す（キーボードで選んだときも）。
            let event = (lparam.0 as u32) & 0xFFFF;
            if matches!(event, WM_LBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU) {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_RETRY_ADD => {
            // サインイン直後は、エクスプローラーが忙しくて登録に失敗することがある。
            let shared = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| Arc::clone(&ctx.shared)));
            if let Some(shared) = shared {
                if notify_icon(hwnd, NIM_ADD, NIF_ICON | NIF_TIP | NIF_MESSAGE, &shared, None) {
                    let _ = KillTimer(hwnd, TIMER_RETRY_ADD);
                    log::info!("トレイのアイコンを登録しました");
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let shared = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| Arc::clone(&ctx.shared)));
            if let Some(shared) = shared {
                notify_icon(hwnd, NIM_DELETE, NOTIFY_ICON_DATA_FLAGS(0), &shared, None);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            let restarted = CONTEXT.with(|c| {
                c.borrow()
                    .as_ref()
                    .filter(|ctx| ctx.taskbar_created != 0 && ctx.taskbar_created == msg)
                    .map(|ctx| Arc::clone(&ctx.shared))
            });
            if let Some(shared) = restarted {
                // エクスプローラーが再起動した。アイコンを登録し直す。
                log::info!("タスクバーが作り直されたため、トレイのアイコンを登録し直します");
                if notify_icon(hwnd, NIM_ADD, NIF_ICON | NIF_TIP | NIF_MESSAGE, &shared, None) {
                    let _ = KillTimer(hwnd, TIMER_RETRY_ADD);
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

/// メニューを今の状態から作って出し、選ばれた項目をメインスレッドへ知らせる。
unsafe fn show_menu(hwnd: HWND) {
    let Some((tx, state)) = CONTEXT.with(|c| {
        c.borrow().as_ref().map(|ctx| {
            let shared = ctx.shared.lock().unwrap_or_else(|p| p.into_inner());
            (ctx.tx.clone(), shared.state.clone())
        })
    }) else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let add = |id: usize, text: &str, checked: bool, enabled: bool| {
        let text = wide(text);
        let mut flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
        if !enabled {
            flags |= MF_GRAYED;
        }
        let _ = AppendMenuW(menu, flags, id, PCWSTR(text.as_ptr()));
    };
    let item = |id: usize, text: &str, checked: bool| add(id, text, checked, true);
    let separator = || {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    };
    // 先頭にアプリ名とバージョンを見出しとして置く（選べない項目）。
    let title = wide(&app_title());
    let _ = AppendMenuW(menu, MF_STRING | MF_DISABLED | MF_GRAYED, 0, PCWSTR(title.as_ptr()));
    separator();
    // 機能の ON/OFF。画面を開く項目と区別できるよう、動作の言葉にする。一時停止している間は
    // 選べない（チェックは利用者が選んだ状態のまま出し、解除するとその状態に戻る）。
    let running = state.pause.is_none();
    add(CMD_REMAP, &format!("値貼り付けを使う（{}）(&V)", state.remap_hotkey), state.remap, running);
    add(CMD_HOTKEYS, "キー割り当てを使う(&K)", state.hotkeys, running);
    add(CMD_HISTORY, "クリップボードの履歴を記録する(&H)", state.history, running);
    add(CMD_IME, "入力モードを表示する(&I)", state.ime_indicator, running);
    match state.pause {
        Some(pause) => item(CMD_RESUME, &pause.resume_label(SystemTime::now()), false),
        None => {
            // 長さを選ぶ子メニュー（親のメニューを片付けると、一緒に片付く）。
            if let Ok(lengths) = CreatePopupMenu() {
                for (id, text) in [
                    (CMD_PAUSE_30, w!("30 分(&3)")),
                    (CMD_PAUSE_60, w!("1 時間(&1)")),
                    (CMD_PAUSE_MANUAL, w!("解除するまで(&M)")),
                ] {
                    let _ = AppendMenuW(lengths, MF_STRING, id, text);
                }
                if AppendMenuW(menu, MF_POPUP, lengths.0 as usize, w!("一時停止(&Z)")).is_err() {
                    let _ = DestroyMenu(lengths);
                }
            }
        }
    }
    separator();
    // 画面を開く。
    add(CMD_HISTORY_LIST, "履歴の一覧を開く(&C)...", false, running);
    item(CMD_SETTINGS, "設定(&S)...", false);
    item(CMD_HOTKEY_WINDOW, "キー割り当ての編集(&E)...", false);
    item(CMD_SNIPPETS, "定型文の編集(&T)...", false);
    item(CMD_LIST, "キー割り当ての一覧(&L)...", false);
    separator();
    item(CMD_STARTUP, "Windows の起動時に実行(&R)", state.startup);
    item(CMD_UPDATE, "更新を確認(&U)", false);
    item(CMD_HELP, "使い方を開く(&P)", false);
    separator();
    item(CMD_QUIT, "終了(&X)", false);

    let mut point = POINT::default();
    let _ = GetCursorPos(&mut point);
    // メニューの外を押したときに閉じるよう、出す前に前面のウィンドウにしておく。
    let _ = SetForegroundWindow(hwnd);
    let chosen = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
        point.x,
        point.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);

    let message = match chosen.0 as usize {
        CMD_REMAP => TrayMessage::Toggle,
        CMD_HOTKEYS => TrayMessage::ToggleHotkeys,
        CMD_HISTORY => TrayMessage::ToggleHistory,
        CMD_IME => TrayMessage::ToggleImeIndicator,
        CMD_RESUME => TrayMessage::Resume,
        CMD_PAUSE_30 => TrayMessage::Pause(PauseLength::Minutes(30)),
        CMD_PAUSE_60 => TrayMessage::Pause(PauseLength::Minutes(60)),
        CMD_PAUSE_MANUAL => TrayMessage::Pause(PauseLength::Manual),
        CMD_HISTORY_LIST => TrayMessage::OpenHistory,
        CMD_SETTINGS => TrayMessage::OpenSettings,
        CMD_HOTKEY_WINDOW => TrayMessage::OpenHotkeys,
        CMD_SNIPPETS => TrayMessage::OpenSnippets,
        CMD_LIST => TrayMessage::ShowList,
        CMD_STARTUP => TrayMessage::ToggleStartup,
        CMD_UPDATE => TrayMessage::CheckUpdate,
        CMD_HELP => TrayMessage::OpenHelp,
        CMD_QUIT => TrayMessage::AskQuit,
        _ => return,
    };
    let _ = tx.send(message);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds)
    }

    fn state(pause: Option<Pause>) -> State {
        State {
            remap_hotkey: "Ctrl+B".into(),
            remap: true,
            hotkeys: false,
            history: true,
            ime_indicator: false,
            startup: false,
            pause,
        }
    }

    #[test]
    fn pause_ends_after_the_chosen_length() {
        let pause = Pause::start(PauseLength::Minutes(60), at(0));
        assert_eq!(pause.check(at(0)), PauseCheck::Continue(pause));
        assert_eq!(pause.check(at(3599)), PauseCheck::Continue(pause));
        assert_eq!(pause.check(at(3600)), PauseCheck::Expired);
        assert_eq!(pause.check(at(99_999)), PauseCheck::Expired);
    }

    #[test]
    fn manual_pause_never_expires() {
        let pause = Pause::start(PauseLength::Manual, at(0));
        assert_eq!(pause.check(at(999_999)), PauseCheck::Continue(Pause::Manual));
    }

    #[test]
    fn pause_is_not_extended_when_the_clock_goes_back() {
        let pause = Pause::start(PauseLength::Minutes(30), at(10_000));
        // 時計が 1 時間以上戻された。残りは、選んだ 30 分までにする。
        assert_eq!(
            pause.check(at(5_000)),
            PauseCheck::Continue(Pause::start(PauseLength::Minutes(30), at(5_000)))
        );
    }

    #[test]
    fn resume_label_shows_the_time_left() {
        let pause = Pause::start(PauseLength::Minutes(30), at(0));
        assert_eq!(pause.resume_label(at(61)), "一時停止を解除（あと 29 分）(&Z)");
        // 時刻を過ぎて、まだ解除していない間も 0 分とは出さない。
        assert_eq!(pause.resume_label(at(1801)), "一時停止を解除（あと 1 分）(&Z)");
        assert_eq!(Pause::Manual.resume_label(at(0)), "一時停止を解除(&Z)");
    }

    #[test]
    fn tooltip_shows_each_feature_and_fits() {
        // 進捗つきの、いちばん長い 1 行目でも、Windows の上限（127 文字）に収まる。
        let title = "アタイの貼り付け v100.100.100 - 更新を取得中 100%";
        let text = State { remap: false, history: false, ..state(None) }.tooltip(title, at(0));
        assert!(text.encode_utf16().count() <= 127, "{}", text.encode_utf16().count());
        assert_eq!(
            state(None).tooltip("題", at(0)),
            "題\n値貼り付け: ON\nキー割り当て: OFF\n履歴の記録: ON\n入力モードの表示: OFF"
        );
    }

    #[test]
    fn tooltip_shows_the_pause_instead_of_features() {
        let pause = Pause::start(PauseLength::Minutes(30), at(0));
        assert_eq!(state(Some(pause)).tooltip("題", at(0)), "題\n一時停止中（あと 30 分）");
        assert_eq!(state(Some(Pause::Manual)).tooltip("題", at(0)), "題\n一時停止中（解除するまで）");
    }
}
