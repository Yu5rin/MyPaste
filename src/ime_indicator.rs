//! IME 入力モードの画面中央表示。
//!
//! Windows 10 1703 以降の標準機能と同じく、IME の入力モード（あ / A / カ / ｶ / Ａ）を
//! 切り替えた瞬間に、画面に大きくモードを表示してすぐフェードアウトさせる。
//!
//! ## 仕組み
//! - 専用スレッドで 100ms ごとに、前面ウィンドウのフォーカス先の IME 状態を調べる。
//!   `ImmGetDefaultIMEWnd` で得た IME ウィンドウへ `WM_IME_CONTROL` を
//!   `SendMessageTimeoutW`（`SMTO_ABORTIFHUNG`）で送るので、相手が固まっていても
//!   こちらが巻き込まれない。管理者権限のウィンドウなど、取れない場合は何もしない。
//! - 表示するかどうかの判断（同じウィンドウ内でモードが変わったときだけ）や
//!   フェード・配置の計算は [`crate::ime_logic`] にあり、Linux でもテストできる。
//! - アプリごとの入力モード: 前面のアプリ（プロセス）が変わったとき、一覧にあるアプリなら
//!   1 度だけ、同じ IME ウィンドウへ `IMC_SETOPENSTATUS` / `IMC_SETCONVERSIONMODE` を送って
//!   入力モードを切り替える（判断は [`crate::ime_logic::AppModeTracker`]）。表示の ON/OFF とは
//!   別に動く。
//! - 表示ウィンドウはクリック透過（`WS_EX_TRANSPARENT`）・非アクティブ
//!   （`WS_EX_NOACTIVATE` と `WM_MOUSEACTIVATE` で `MA_NOACTIVATE`）・タスクバー非表示
//!   （`WS_EX_TOOLWINDOW`）・最前面（`WS_EX_TOPMOST`）。表示も `SWP_NOACTIVATE` で
//!   行うため、利用者の入力先を奪わない。
//! - 不透明度はレイヤードウィンドウの `SetLayeredWindowAttributes` で変え、角丸は
//!   `SetWindowRgn` で切り抜く。
//!
//! ## 出し方の設定（[`Params`]）
//! - 位置: 前面ウィンドウのあるモニターの中央（既定）・マウスカーソルの近く・
//!   入力位置（キャレット）の近く。入力位置は `GetGUIThreadInfo` の `rcCaret` から取るが、
//!   独自に文字を描くアプリ（ブラウザーなど）では取れないことがあり、その場合は中央に出す。
//! - 配色（ダーク・ライト）と不透明度。
//! - 全画面のアプリの間は出さない（`SHQueryUserNotificationState`）。
//!
//! いずれも [`set_params`] で起動中にも変えられ、設定画面からは [`preview`] で試しに
//! 表示できる。キーボードフック（[`crate::keyboard`]）とは別スレッドで動くため、
//! Ctrl+B のリマップには影響しない。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::core::{w, Interface, VARIANT};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
    DrawTextW, EndPaint, FillRect, GetMonitorInfoW, InvalidateRect, MonitorFromPoint,
    MonitorFromWindow, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, ANTIALIASED_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, FF_DONTCARE, FW_BOLD, HFONT, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IAccessible, IUIAutomation, IUIAutomation2, IUIAutomationElement,
    IUIAutomationTextPattern2, IUIAutomationTextRange, IUIAutomationValuePattern,
    ObjectFromLresult, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
    TextUnit_Character, UIA_ComboBoxControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_TextPattern2Id, UIA_ValuePatternId,
};
use windows::Win32::System::SystemInformation::{GetTickCount, OSVERSIONINFOW};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorInfo, GetCursorPos,
    SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    LoadCursorW, CURSORINFO, IDC_IBEAM,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetWindowRect, GetWindowThreadProcessId,
    KillTimer,
    PostMessageW, PostThreadMessageW, RegisterClassW, SendMessageTimeoutW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
    GUITHREADINFO, OBJID_CARET, WM_GETOBJECT, HTTRANSPARENT, HWND_TOPMOST, LWA_ALPHA, MA_NOACTIVATE, MSG, SMTO_ABORTIFHUNG,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WM_APP, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT,
    WM_QUIT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::ImeIndicatorSettings;
use crate::ime_logic::{
    self, AppModeRule, AppModeTracker, Badge, BadgeInput, BadgeMoment, BadgeTracker, BadgeWhen,
    ImeChange, ImeMode, ModeTracker, Position, ReadabilityLog, Theme,
};

/// IME の状態を調べる間隔（ミリ秒）。
const POLL_INTERVAL_MS: u32 = 100;
/// フェード中の再描画の間隔（ミリ秒）。
const ANIM_INTERVAL_MS: u32 = 16;
/// IME への問い合わせのタイムアウト（ミリ秒）。相手が固まっていても待たない。
const QUERY_TIMEOUT_MS: u32 = 50;
/// マウスカーソルや入力位置から離す距離（96 DPI 基準のピクセル）。
const NEAR_GAP: i32 = 16;

/// `WM_IME_CONTROL`。IME ウィンドウへ状態を問い合わせるメッセージ。
const WM_IME_CONTROL: u32 = 0x0283;
/// `IMC_GETCONVERSIONMODE`。
const IMC_GETCONVERSIONMODE: usize = 0x0001;
/// `IMC_GETOPENSTATUS`。
const IMC_GETOPENSTATUS: usize = 0x0005;
/// `IMC_SETCONVERSIONMODE`。
const IMC_SETCONVERSIONMODE: usize = 0x0002;
/// `IMC_SETOPENSTATUS`。
const IMC_SETOPENSTATUS: usize = 0x0006;

/// タイマーの識別子: IME 状態の監視。
const TIMER_POLL: usize = 1;
/// タイマーの識別子: フェード。
const TIMER_ANIM: usize = 2;
/// マウスカーソルに付いて動かす小さな印の、位置を直すタイマー。
const TIMER_BADGE: usize = 3;
/// アクセシビリティの情報を問い合わせるときに待つ時間（ミリ秒）。
const ACC_QUERY_TIMEOUT_MS: u32 = 100;
/// 専用のスレッドで調べた入力位置を、この時間（ミリ秒）より新しいときだけ使う。
const ACC_RESULT_FRESH_MS: u32 = 400;
/// 小さな印をマウスに付いて動かすときの、位置を直す間隔（ミリ秒）。
const BADGE_FOLLOW_INTERVAL_MS: u32 = 30;
/// 小さな印の不透明度（0〜255）。
/// 小さな印と入力位置の間（96 DPI 基準のピクセル）。
const BADGE_CARET_GAP: i32 = 3;
/// 小さな印とマウスカーソルの間（96 DPI 基準のピクセル）と、カーソルの絵の高さの見込み。
const BADGE_MOUSE_GAP: i32 = 14;
const BADGE_MOUSE_BELOW: i32 = 8;

/// 試しに表示する（設定画面のプレビュー）。表示の設定は [`PREVIEW`] に置いてから送る。
const WM_APP_PREVIEW: u32 = WM_APP + 1;
/// お知らせを表示する（キー割り当ての結果など）。文字は [`NOTICE`] に置いてから送る。
const WM_APP_NOTICE: u32 = WM_APP + 2;

/// 表示の ON/OFF。トレイメニューから切り替えられ、監視スレッドが毎回見る（アプリごとの
/// 入力モードは、これとは別に [`Params::app_modes_enabled`] で決める）。
static ENABLED: AtomicBool = AtomicBool::new(true);
/// 表示の設定。
static PARAMS: Mutex<Params> = Mutex::new(Params::DEFAULT);
/// プレビューで使う表示の設定（[`preview`] が置き、監視スレッドが取り出す）。
static PREVIEW: Mutex<Option<Params>> = Mutex::new(None);
/// お知らせに出す文字（[`notify`] が置き、監視スレッドが取り出す）。
static NOTICE: Mutex<Option<&'static str>> = Mutex::new(None);
/// 表示ウィンドウ（プレビューの依頼先）。0 は未作成。
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// 表示の時間（ミリ秒）。
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// 消え始めるまでの表示時間。
    pub hold_ms: u64,
    /// フェードアウトにかける時間。
    pub fade_ms: u64,
}

/// 表示の設定（と、アプリごとの入力モード）。
#[derive(Debug, Clone)]
pub struct Params {
    pub timing: Timing,
    /// 一辺（96 DPI 基準のピクセル）。
    pub size: u32,
    pub position: Position,
    pub theme: Theme,
    /// 不透明度（%）。
    pub opacity: u32,
    /// 全画面のアプリの間は表示しない。
    pub hide_in_fullscreen: bool,
    /// スクリーンショットや画面共有に写さない。
    pub hide_from_capture: bool,
    /// 切り替えたときに、画面に大きく表示する。
    pub flash: bool,
    /// いまの入力モードを、小さな印で出すか。
    pub badge_enabled: bool,
    /// 小さな印を出す場所。
    pub badge: Badge,
    /// 小さな印の一辺（96 DPI 基準のピクセル）。
    pub badge_size: u32,
    /// 小さな印を出すとき・出しておく時間（ミリ秒）・不透明度（%）。
    pub badge_when: BadgeWhen,
    pub badge_hold_ms: u64,
    pub badge_opacity: u32,
    /// 「おまかせ」のとき、マウスカーソルが文字入力の形になったら小さな印を出す。
    pub badge_on_ibeam: bool,
    /// 「おまかせ」のとき、入力位置の横では出し続ける（打っている間は消す）。
    pub badge_keep_at_caret: bool,
    /// アプリに切り替えたときに、入力モードを自動で切り替えるか（表示の ON/OFF とは別）。
    pub app_modes_enabled: bool,
    /// アプリごとの入力モード。
    pub app_modes: Vec<AppModeRule>,
}

/// キーを打った・マウスのボタンを押した時刻（`GetTickCount`。0 は「まだ見ていないものは無い」）。
/// キーボードとマウスのフックが書き、監視が読んで 0 に戻す。
static KEY_TICK: AtomicU32 = AtomicU32::new(0);
static CLICK_TICK: AtomicU32 = AtomicU32::new(0);

/// 最後の監視で、前面の入力欄の IME がオンで、英数（半角）以外の入力モードだったか
/// （監視が 100ms ごとに書き、キーボードフックが読む）。入力モードの表示もアプリごとの
/// 入力モードも使っていないときや、状態が取れないとき（管理者として動くアプリなど）は偽。
static JAPANESE_INPUT: AtomicBool = AtomicBool::new(false);

/// IME が日本語などを入力するモード（変換中の文字をフックからは見られない状態）か
/// （キーボードフックから呼ぶ。文字の入力のきっかけを、このときは見ない）。分からなければ偽。
pub fn japanese_input_active() -> bool {
    JAPANESE_INPUT.load(Ordering::Relaxed)
}

/// 文字のキーを打った（キーボードフックから呼ぶ。小さな印を出すきっかけ）。
pub fn note_key() {
    KEY_TICK.store(unsafe { GetTickCount() }.max(1), Ordering::Relaxed);
}

/// マウスのボタンを押した（マウスフックから呼ぶ。入力欄をクリックしたときに、小さな印を出す）。
pub fn note_click() {
    CLICK_TICK.store(unsafe { GetTickCount() }.max(1), Ordering::Relaxed);
}

impl Params {
    const DEFAULT: Params = Params {
        timing: Timing {
            hold_ms: 400,
            fade_ms: ime_logic::DEFAULT_FADE_MS,
        },
        size: 120,
        position: Position::Center,
        theme: Theme::Dark,
        opacity: ime_logic::DEFAULT_OPACITY,
        hide_in_fullscreen: true,
        hide_from_capture: true,
        flash: true,
        badge_enabled: false,
        badge: Badge::Caret,
        badge_size: ime_logic::DEFAULT_BADGE_SIZE,
        badge_when: BadgeWhen::Auto,
        badge_hold_ms: ime_logic::DEFAULT_BADGE_HOLD_MS,
        badge_opacity: ime_logic::DEFAULT_BADGE_OPACITY,
        badge_on_ibeam: false,
        badge_keep_at_caret: true,
        app_modes_enabled: true,
        app_modes: Vec::new(),
    };

    /// 設定ファイルの値から作る（範囲外は丸め、知らない値は既定にする）。
    pub fn from_settings(settings: &ImeIndicatorSettings) -> Params {
        Params {
            timing: Timing {
                hold_ms: settings.hold_ms,
                fade_ms: settings.fade_ms,
            },
            size: settings.size,
            position: Position::from_setting(&settings.position),
            theme: Theme::from_setting(&settings.theme),
            opacity: settings.opacity,
            hide_in_fullscreen: settings.hide_in_fullscreen,
            hide_from_capture: settings.hide_from_capture,
            flash: settings.flash,
            badge_enabled: settings.badge_enabled,
            badge: Badge::from_setting(&settings.badge),
            badge_size: settings.badge_size,
            badge_when: BadgeWhen::from_setting(&settings.badge_when),
            badge_hold_ms: settings.badge_hold_ms,
            badge_opacity: settings.badge_opacity,
            badge_on_ibeam: settings.badge_on_ibeam,
            badge_keep_at_caret: settings.badge_keep_at_caret,
            app_modes_enabled: settings.app_modes_enabled,
            app_modes: ime_logic::app_mode_rules(
                settings.app_modes.iter().map(|r| (r.app.as_str(), r.mode.as_str())),
            ),
        }
        .clamped()
    }

    /// 設定できる範囲に丸める。極端な値で画面を覆ったり、見えなくなったりしないように。
    fn clamped(self) -> Params {
        Params {
            timing: Timing {
                hold_ms: self
                    .timing
                    .hold_ms
                    .clamp(ime_logic::HOLD_MS_MIN, ime_logic::HOLD_MS_MAX),
                fade_ms: self
                    .timing
                    .fade_ms
                    .clamp(ime_logic::FADE_MS_MIN, ime_logic::FADE_MS_MAX),
            },
            size: self.size.clamp(ime_logic::SIZE_MIN, ime_logic::SIZE_MAX),
            opacity: self
                .opacity
                .clamp(ime_logic::OPACITY_MIN, ime_logic::OPACITY_MAX),
            badge_size: self
                .badge_size
                .clamp(ime_logic::BADGE_SIZE_MIN, ime_logic::BADGE_SIZE_MAX),
            badge_hold_ms: self
                .badge_hold_ms
                .clamp(ime_logic::BADGE_HOLD_MS_MIN, ime_logic::BADGE_HOLD_MS_MAX),
            badge_opacity: self
                .badge_opacity
                .clamp(ime_logic::BADGE_OPACITY_MIN, ime_logic::BADGE_OPACITY_MAX),
            ..self
        }
    }
}

/// 表示の設定を変える（起動時と、設定画面で保存したとき）。範囲外は丸める。
pub fn set_params(params: Params) {
    let params = params.clamped();
    log::info!("入力モード表示の設定: {params:?}");
    *PARAMS.lock().unwrap_or_else(|p| p.into_inner()) = params;
}

fn current_params() -> Params {
    PARAMS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// アプリごとの入力モードを使うか（ON で、一覧が空でないとき）と、その一覧。
fn current_app_modes() -> Option<Vec<AppModeRule>> {
    let params = PARAMS.lock().unwrap_or_else(|p| p.into_inner());
    (params.app_modes_enabled && !params.app_modes.is_empty()).then(|| params.app_modes.clone())
}

/// 指定した設定で、試しに「あ」を表示する（機能が OFF でも、全画面のアプリの間でも表示する）。
/// 監視スレッドが動いていなければ何もせず `false` を返す。
pub fn preview(params: Params) -> bool {
    let window = WINDOW.load(Ordering::SeqCst);
    if window == 0 {
        return false;
    }
    *PREVIEW.lock().unwrap_or_else(|p| p.into_inner()) = Some(params.clamped());
    unsafe {
        PostMessageW(
            HWND(window as *mut core::ffi::c_void),
            WM_APP_PREVIEW,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

/// 入力モードと同じ配色の横長の四角で、短いお知らせ（例 `"手前に固定しました"`）を表示する。
/// キー割り当ての結果を知らせるのに使う。読み終えられるよう、入力モードより長く出す。
/// 入力モード表示が OFF でも表示する。監視スレッドが動いていなければ `false`。
pub fn notify(label: &'static str) -> bool {
    let window = WINDOW.load(Ordering::SeqCst);
    if window == 0 {
        return false;
    }
    *NOTICE.lock().unwrap_or_else(|p| p.into_inner()) = Some(label);
    unsafe {
        PostMessageW(
            HWND(window as *mut core::ffi::c_void),
            WM_APP_NOTICE,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

/// 機能の ON/OFF を切り替える（トレイメニューから呼ぶ）。
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::SeqCst);
}

/// いま有効かどうか。
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// 監視スレッドのハンドル。[`Indicator::stop`] で確実に止めること。
pub struct Indicator {
    thread: Option<JoinHandle<()>>,
    thread_id: u32,
}

impl Indicator {
    /// 監視スレッドを止め、表示ウィンドウを破棄して終わるのを待つ。
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(thread) = self.thread.take() {
            if self.thread_id != 0 {
                unsafe {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            let _ = thread.join();
        }
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        // stop() を呼び忘れても、スレッドを残したまま終わらないようにする。
        self.shutdown();
    }
}

/// 監視を始める。表示ウィンドウの作成に失敗した場合は `None`（機能を使わないだけで、
/// アプリの他の機能には影響しない）。
pub fn start(settings: &ImeIndicatorSettings) -> Option<Indicator> {
    set_enabled(settings.enabled);
    set_params(Params::from_settings(settings));

    let (tx, rx) = mpsc::channel::<u32>();
    let thread = std::thread::spawn(move || thread_main(tx));
    match rx.recv() {
        Ok(0) | Err(_) => {
            let _ = thread.join();
            log::warn!("入力モード表示を開始できませんでした");
            None
        }
        Ok(thread_id) => Some(Indicator {
            thread: Some(thread),
            thread_id,
        }),
    }
}

/// 監視スレッドの状態。ウィンドウプロシージャからも触るため、スレッドローカルに置く。
struct State {
    hwnd: HWND,
    tracker: ModeTracker,
    /// アプリごとの入力モードを、切り替えたときに 1 度だけ当てるための状態。
    app_modes: AppModeTracker,
    /// 表示中の内容。
    showing: Option<Showing>,
    /// 作成済みのフォントと、その文字の高さ（DPI が変わったら作り直す）。
    font: Option<(HFONT, i32)>,
    /// 現在の幅と高さ（実際のピクセル）。描画に使う。
    size: (i32, i32),
    /// IME の状態を取れたかの記録を、増やしすぎないための控え。
    readability: ReadabilityLog,
    /// いまの入力モードを出し続ける小さな印（[`Badge`]）。
    badge: BadgeState,
    /// スクリーンショットに写さない指定を、いま当てているか（まだなら `None`）。
    capture_hidden: Option<bool>,
}

/// 小さな印の状態。
struct BadgeState {
    hwnd: HWND,
    /// 出しているモード（出していなければ `None`）。
    mode: Option<ImeMode>,
    /// 出している一辺（実際のピクセル）。
    size: i32,
    /// マウスカーソルに付いて動かしているか（入力位置が分からないときも）。
    follows_mouse: bool,
    /// 作成済みのフォントと、その文字の高さ。
    font: Option<(HFONT, i32)>,
    /// きっかけ（入力欄に来た・クリックした・モードが切り替わった など）と、キーを打った時刻。
    tracker: BadgeTracker,
    /// いまの不透明度（0〜255。変わったときだけ当て直す）。
    alpha: u8,
}

/// 表示中の内容。
#[derive(Clone, Copy)]
struct Showing {
    /// 表示する文字（入力モードの `あ` など。お知らせでは短い文）。
    label: &'static str,
    started: Instant,
    timing: Timing,
    /// 最大の不透明度（0〜255）。
    alpha: u8,
    theme: Theme,
    /// 設定画面のプレビューやお知らせか（機能が OFF でも消さない）。
    forced: bool,
}

/// 何として表示するか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// 入力モードが切り替わった。
    Mode,
    /// 設定画面のプレビュー。
    Preview,
    /// お知らせ（横長の四角で、長めに出す）。
    Notice,
}

/// 前面ウィンドウから読み取った状態。
struct Observed {
    /// フォーカス先のウィンドウ（「同じウィンドウ内での変化か」の判定に使う）。
    focus: HWND,
    /// フォーカス先の IME ウィンドウ（入力モードを切り替えるときの送り先）。
    ime_window: HWND,
    /// IME のオン・オフと変換モード。
    open: bool,
    conversion: u32,
    mode: ImeMode,
    /// 入力位置（キャレット）の画面座標。取れなければ `None`。
    caret: Option<RECT>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn thread_main(ready: mpsc::Sender<u32>) {
    unsafe {
        // 念のため COM を初期化しておく（このスレッドは終了まで動く。入力位置をアクセシビリティの
        // 情報から調べるのは、専用のスレッドで行う）。
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Some(hwnd) = create_window() else {
            let _ = ready.send(0);
            return;
        };
        // 小さな印のウィンドウ。作れなくても、切り替えたときの表示は使える。
        let badge_hwnd = create_badge_window().unwrap_or_default();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                tracker: ModeTracker::default(),
                app_modes: AppModeTracker::default(),
                showing: None,
                font: None,
                size: (0, 0),
                readability: ReadabilityLog::default(),
                badge: BadgeState {
                    hwnd: badge_hwnd,
                    mode: None,
                    size: 0,
                    follows_mouse: false,
                    font: None,
                    tracker: BadgeTracker::default(),
                    alpha: 0,
                },
                capture_hidden: None,
            })
        });
        WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);

        SetTimer(hwnd, TIMER_POLL, POLL_INTERVAL_MS, None);
        let _ = ready.send(GetCurrentThreadId());

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            // 0 = WM_QUIT、-1 = エラー。どちらも抜ける。
            if ret.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 後始末。タイマー・フォント・ウィンドウを確実に破棄する。
        WINDOW.store(0, Ordering::SeqCst);
        let _ = KillTimer(hwnd, TIMER_POLL);
        let _ = KillTimer(hwnd, TIMER_ANIM);
        let _ = KillTimer(hwnd, TIMER_BADGE);
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().take() {
                if let Some((font, _)) = state.font {
                    let _ = DeleteObject(font);
                }
                if let Some((font, _)) = state.badge.font {
                    let _ = DeleteObject(font);
                }
                if !state.badge.hwnd.is_invalid() {
                    let _ = DestroyWindow(state.badge.hwnd);
                }
            }
        });
        let _ = DestroyWindow(hwnd);
    }
}

/// 表示用のウィンドウを作る（最初は非表示）。
unsafe fn create_window() -> Option<HWND> {
    let instance = GetModuleHandleW(None).ok()?;
    let class_name = w!("AtaiPasteImeIndicator");
    let class = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        log::warn!("入力モード表示のウィンドウクラスを登録できませんでした");
        return None;
    }
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        class_name,
        w!("アタイの貼り付け 入力モード"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        instance,
        None,
    )
    .ok()?;
    Some(hwnd)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // クリックされてもアクティブにならない。
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // マウスは下のウィンドウへ素通しする。
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_TIMER => {
            match wparam.0 {
                TIMER_POLL => on_poll(),
                TIMER_ANIM => on_anim(),
                TIMER_BADGE => follow_mouse_with_badge(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_PAINT => {
            on_paint(hwnd);
            LRESULT(0)
        }
        WM_APP_PREVIEW => {
            let params = PREVIEW.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(params) = params {
                // 入力位置はプレビューでは取れない（前面は設定画面）ので、中央に出す。
                show(ImeMode::Hiragana.label(), None, &params, Shown::Preview);
            }
            LRESULT(0)
        }
        WM_APP_NOTICE => {
            let label = NOTICE.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(label) = label {
                show(label, None, &current_params(), Shown::Notice);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 写さない指定（`WDA_EXCLUDEFROMCAPTURE`）が使える Windows のビルド番号（Windows 10 バージョン 2004）。
const BUILD_EXCLUDE_FROM_CAPTURE: u32 = 19041;

#[link(name = "ntdll")]
extern "system" {
    /// Windows の本当のバージョンを返す（`GetVersionExW` と違い、マニフェストに左右されない）。
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

/// Windows のビルド番号。取れなければ 0。
fn windows_build() -> u32 {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // 0 は STATUS_SUCCESS。
    if unsafe { RtlGetVersion(&mut info) } == 0 {
        info.dwBuildNumber
    } else {
        0
    }
}

/// 表示のウィンドウを、スクリーンショットや画面共有に写すかどうかを、設定に合わせる
/// （変わったときだけ）。写さない指定は Windows 10 バージョン 2004（ビルド 19041）以降で使える。
/// それより前では、写さない代わりに黒い四角が写ってしまうので指定せず、そのまま写す。
unsafe fn apply_capture_setting() {
    let hide = current_params().hide_from_capture;
    let windows = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let state = s.as_mut()?;
        if state.capture_hidden == Some(hide) {
            return None;
        }
        state.capture_hidden = Some(hide);
        Some([state.hwnd, state.badge.hwnd])
    });
    let Some(windows) = windows else {
        return;
    };
    let affinity = if hide && windows_build() >= BUILD_EXCLUDE_FROM_CAPTURE {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    for window in windows {
        if !window.is_invalid() {
            if let Err(e) = SetWindowDisplayAffinity(window, affinity) {
                log::debug!("入力モードの表示: スクリーンショットに写さない指定ができませんでした: {e}");
            }
        }
    }
}

/// 100ms ごとの監視。
unsafe fn on_poll() {
    apply_capture_setting();
    let enabled = is_enabled();
    // アプリごとの入力モードは、表示を OFF にしていても使う。
    let app_modes = current_app_modes();
    let mut observed = if enabled || app_modes.is_some() {
        query_foreground_ime(enabled && needs_accessible_caret(&current_params()))
    } else {
        None
    };
    apply_app_mode(app_modes.as_deref(), observed.as_mut());
    JAPANESE_INPUT.store(
        observed.as_ref().is_some_and(|o| o.open && o.mode != ImeMode::AlnumHalf),
        Ordering::Relaxed,
    );

    let to_show = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let state = s.as_mut()?;
        if !enabled {
            state.tracker.reset();
            state.readability.reset();
            return None;
        }
        let line = state.readability.observe(observed.is_some(), || {
            crate::excel_check::foreground_process_name().unwrap_or_else(|| "不明".into())
        });
        if let Some(line) = line {
            log::debug!("{line}");
        }
        state
            .tracker
            .observe(observed.as_ref().map(|o| (o.focus.0 as isize, o.mode)))
    });

    update_badge(if enabled { observed.as_ref() } else { None });

    if !enabled {
        // OFF にしたら表示中のものも消す。ただし設定画面のプレビューは残す。
        let previewing = STATE.with(|s| {
            s.borrow()
                .as_ref()
                .and_then(|state| state.showing)
                .is_some_and(|showing| showing.forced)
        });
        if !previewing {
            hide();
        }
        return;
    }
    if let (Some(mode), Some(observed)) = (to_show, observed) {
        let params = current_params();
        if !params.flash {
            return;
        }
        if params.hide_in_fullscreen && is_fullscreen_app_running() {
            log::debug!("入力モード: {} に切り替わりました（全画面のアプリのため表示しません）", mode.label());
            return;
        }
        log::debug!("入力モード: {} を表示します（位置: {}）", mode.label(), params.position.as_setting());
        show(mode.label(), observed.caret, &params, Shown::Mode);
    }
}

/// アプリに切り替えたときに、そのアプリの入力モードにする（1 度だけ）。`rules` は使う一覧
/// （使わないときは `None`）。切り替えたら `observed` を切り替えたあとの状態に直す。切り替えた
/// あとの状態を、表示側は「ウィンドウを移ったときの状態」として受け取るので、大きな表示は出ない。
unsafe fn apply_app_mode(rules: Option<&[AppModeRule]>, observed: Option<&mut Observed>) {
    let Some(rules) = rules else {
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                state.app_modes.reset();
            }
        });
        return;
    };
    let foreground = GetForegroundWindow();
    let app = if foreground.is_invalid() {
        None
    } else {
        let mut pid = 0u32;
        GetWindowThreadProcessId(foreground, Some(&mut pid));
        (pid != 0).then_some(pid)
    };
    let ime = observed.as_ref().map(|o| (o.open, o.conversion));
    let change = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let state = s.as_mut()?;
        state.app_modes.observe(app, ime, || {
            // 自分自身のウィンドウ（設定画面など）は対象外。
            if app == Some(GetCurrentProcessId()) {
                return None;
            }
            let name = crate::excel_check::process_name_of_window(foreground)?;
            ime_logic::app_mode_for(rules, &name)
        })
    });
    let (Some(change), Some(observed)) = (change, observed) else {
        return;
    };
    set_ime_state(observed.ime_window, change);
    // 切り替えたあとの状態を読み直す（読めなければ、送った値になったことにする）。
    let open = send_ime_control(observed.ime_window, IMC_GETOPENSTATUS)
        .map(|v| v != 0)
        .unwrap_or(change.open.unwrap_or(observed.open));
    let conversion = send_ime_control(observed.ime_window, IMC_GETCONVERSIONMODE)
        .map(|v| v as u32)
        .unwrap_or(change.conversion.unwrap_or(observed.conversion));
    let before = observed.mode;
    observed.open = open;
    observed.conversion = conversion;
    observed.mode = ime_logic::mode_from_status(open, conversion);
    log::debug!(
        "入力モード: アプリに合わせて {} から {} に切り替えました",
        before.label(),
        observed.mode.label()
    );
    // 表示側には、切り替えたあとの状態を「別のウィンドウへ移った」ものとして渡す。
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            state.tracker.reset();
        }
    });
}

/// IME の状態を変える（オン・オフ、続けて変換モード）。届かなくても何もしない。
unsafe fn set_ime_state(ime_window: HWND, change: ImeChange) {
    if let Some(open) = change.open {
        let _ = send_ime_control_with(ime_window, IMC_SETOPENSTATUS, isize::from(open));
    }
    if let Some(conversion) = change.conversion {
        let _ = send_ime_control_with(ime_window, IMC_SETCONVERSIONMODE, conversion as isize);
    }
}

/// 小さな印のウィンドウを作る（最初は非表示）。
unsafe fn create_badge_window() -> Option<HWND> {
    let instance = GetModuleHandleW(None).ok()?;
    let class_name = w!("AtaiPasteImeBadge");
    let class = WNDCLASSW {
        lpfnWndProc: Some(badge_wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        log::warn!("入力モードの小さな印のウィンドウクラスを登録できませんでした");
        return None;
    }
    CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        class_name,
        w!("アタイの貼り付け 入力モードの印"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        instance,
        None,
    )
    .ok()
}

unsafe extern "system" fn badge_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            paint_badge(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// マウスカーソルが、Windows 標準の文字入力の形（I の形）か。独自の形を使うアプリでは分からない。
unsafe fn cursor_is_ibeam() -> bool {
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if GetCursorInfo(&mut info).is_err() || info.hCursor.is_invalid() {
        return false;
    }
    LoadCursorW(None, IDC_IBEAM).is_ok_and(|ibeam| ibeam == info.hCursor)
}

/// いまの入力モードを、小さな印で出す（設定で選んだ場所・ときに）。読み取れないとき・
/// 出さない設定のとき・全画面のアプリの間（その設定のとき）は消す。
unsafe fn update_badge(observed: Option<&Observed>) {
    let params = current_params();
    // きっかけ（キーを打った・入力欄をクリックした・モードが変わった・マウスカーソルが文字入力の
    // 形になった）を調べる。出さないときも毎回見て、古いきっかけを残さない。
    let now = GetTickCount();
    let key = KEY_TICK.swap(0, Ordering::Relaxed) != 0;
    let click = CLICK_TICK.swap(0, Ordering::Relaxed) != 0;
    let ibeam = cursor_is_ibeam();
    let caret_known = observed.is_some_and(|o| o.caret.is_some());
    // 入力位置を知らせない入力欄のために、押したあと、フォーカスが編集できる入力欄にあるかを
    // 調べる（エクスプローラーのアドレスバーのように、押す前は I の形でない欄もある）。結果は
    // 専用のスレッドから少しあとに届く。
    let pending = STATE.with(|s| s.borrow().as_ref().and_then(|st| st.badge.tracker.pending_click()));
    let pending = if click { Some((now, ibeam)) } else { pending };
    let wants_focus_check = params.badge_enabled
        && params.badge_when != BadgeWhen::Always
        && observed.is_some()
        && !caret_known;
    let focus_editable = match pending {
        Some((at, _)) if wants_focus_check => {
            request_focus_check(now);
            focus_editable_since(at)
        }
        _ => false,
    };
    let times = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let badge = &mut s.as_mut()?.badge;
        let input = BadgeInput {
            now,
            key,
            click,
            ibeam,
            mode: observed.map(|o| o.mode),
            focus: observed.map_or(0, |o| o.focus.0 as isize),
            caret_known,
            focus_editable,
        };
        badge.tracker.step(params.badge_when, params.badge_on_ibeam, input);
        Some((badge.tracker.key, badge.tracker.trigger))
    });
    let (key, trigger) = times.unwrap_or((None, None));
    let moment = BadgeMoment {
        // 入力位置の横に出せるとき（入力位置が分かり、そこに出す設定のとき）。
        at_caret: params.badge == Badge::Caret && caret_known,
        key,
        trigger,
        now,
    };
    if !ime_logic::badge_visible(
        params.badge_when,
        params.badge_keep_at_caret,
        moment,
        params.badge_hold_ms,
    ) {
        hide_badge();
        return;
    }
    let place = if params.badge_enabled { params.badge } else { Badge::Off };
    let target = match (place, observed) {
        (Badge::Off, _) | (_, None) => None,
        (_, Some(_)) if params.hide_in_fullscreen && is_fullscreen_app_running() => None,
        (badge, Some(observed)) => {
            // 入力位置の横に出す設定でも、入力位置が分からないアプリではマウスの横に出す。
            let caret = if badge == Badge::Caret { observed.caret } else { None };
            Some((observed.mode, caret))
        }
    };
    let Some((mode, caret)) = target else {
        hide_badge();
        return;
    };
    let anchor = match caret {
        Some(rc) => Some((POINT { x: rc.right, y: rc.top }, rc.bottom, BADGE_CARET_GAP)),
        None => {
            let mut cursor = POINT::default();
            // マウスカーソルの絵にかからないよう、その右下に置く。
            GetCursorPos(&mut cursor)
                .is_ok()
                .then_some((cursor, cursor.y + BADGE_MOUSE_BELOW, BADGE_MOUSE_GAP))
        }
    };
    let Some((point, below, gap)) = anchor else {
        hide_badge();
        return;
    };
    let Some((work, dpi)) = monitor_info(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST)) else {
        hide_badge();
        return;
    };
    let size = ime_logic::scale_for_dpi(params.badge_size as i32, dpi);
    let (x, y) = ime_logic::origin_near_point(
        point.x,
        point.y,
        below,
        (work.left, work.top, work.right, work.bottom),
        size,
        ime_logic::scale_for_dpi(gap, dpi),
    );
    let follows_mouse = caret.is_none();

    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(state) = s.as_mut() else { return };
        let main = state.hwnd;
        let badge = &mut state.badge;
        if badge.hwnd.is_invalid() {
            return;
        }
        let font_height = size * 70 / 100;
        if badge.font.map(|(_, h)| h) != Some(font_height) {
            if let Some((old, _)) = badge.font.take() {
                let _ = DeleteObject(old);
            }
            let font = CreateFontW(
                -font_height,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                ANTIALIASED_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Yu Gothic UI"),
            );
            if !font.is_invalid() {
                badge.font = Some((font, font_height));
            }
        }
        let changed = badge.mode != Some(mode) || badge.size != size;
        if badge.size != size {
            let radius = size / 3;
            let region = CreateRoundRectRgn(0, 0, size + 1, size + 1, radius, radius);
            // SetWindowRgn が成功すると、リージョンの所有権はウィンドウへ移る（削除しない）。
            SetWindowRgn(badge.hwnd, region, true);
        }
        let was_hidden = badge.mode.is_none();
        badge.mode = Some(mode);
        badge.size = size;
        let alpha = (params.badge_opacity.min(100) * 255 / 100) as u8;
        if was_hidden || badge.alpha != alpha {
            badge.alpha = alpha;
            let _ = SetLayeredWindowAttributes(badge.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
        let _ = SetWindowPos(
            badge.hwnd,
            HWND_TOPMOST,
            x,
            y,
            size,
            size,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        if changed {
            let _ = InvalidateRect(badge.hwnd, None, true);
        }
        // マウスに付いて動かす間は、なめらかに動くよう短い間隔で位置を直す。
        if follows_mouse != badge.follows_mouse || was_hidden {
            badge.follows_mouse = follows_mouse;
            if follows_mouse {
                SetTimer(main, TIMER_BADGE, BADGE_FOLLOW_INTERVAL_MS, None);
            } else {
                let _ = KillTimer(main, TIMER_BADGE);
            }
        }
    });
}

/// マウスカーソルに付いて動かしている印の位置を直す（短い間隔で呼ばれる）。
unsafe fn follow_mouse_with_badge() {
    let Some((hwnd, size)) = STATE.with(|s| {
        s.borrow().as_ref().and_then(|state| {
            let badge = &state.badge;
            (badge.mode.is_some() && badge.follows_mouse).then_some((badge.hwnd, badge.size))
        })
    }) else {
        return;
    };
    let mut cursor = POINT::default();
    if GetCursorPos(&mut cursor).is_err() {
        return;
    }
    let Some((work, dpi)) = monitor_info(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)) else {
        return;
    };
    let (x, y) = ime_logic::origin_near_point(
        cursor.x,
        cursor.y,
        cursor.y + BADGE_MOUSE_BELOW,
        (work.left, work.top, work.right, work.bottom),
        size,
        ime_logic::scale_for_dpi(BADGE_MOUSE_GAP, dpi),
    );
    let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
}

/// 小さな印を消す。
unsafe fn hide_badge() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(state) = s.as_mut() else { return };
        if state.badge.mode.take().is_some() {
            let _ = KillTimer(state.hwnd, TIMER_BADGE);
            state.badge.follows_mouse = false;
            let _ = ShowWindow(state.badge.hwnd, SW_HIDE);
        }
    });
}

/// 小さな印を描く（モードごとの色の角丸に、モードの文字）。
unsafe fn paint_badge(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    STATE.with(|s| {
        let s = s.borrow();
        let Some(state) = s.as_ref() else { return };
        let Some(mode) = state.badge.mode else { return };
        let (background, foreground) = ime_logic::badge_colors(mode);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: state.badge.size,
            bottom: state.badge.size,
        };
        let brush = CreateSolidBrush(COLORREF(background));
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush);
        let old_font = state
            .badge
            .font
            .map(|(font, _)| SelectObject(hdc, font))
            .unwrap_or(HGDIOBJ::default());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(foreground));
        let mut text: Vec<u16> = mode.label().encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut text,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if !old_font.is_invalid() {
            SelectObject(hdc, old_font);
        }
    });
    let _ = EndPaint(hwnd, &ps);
}

/// 全画面のアプリ（ゲーム・動画・プレゼンテーションなど）が前面にあるか。
unsafe fn is_fullscreen_app_running() -> bool {
    matches!(
        SHQueryUserNotificationState(),
        Ok(state) if state == QUNS_BUSY
            || state == QUNS_RUNNING_D3D_FULL_SCREEN
            || state == QUNS_PRESENTATION_MODE
    )
}

/// アクセシビリティの情報から入力位置を調べる必要があるか。入力位置を使う設定のときだけ調べる
/// （ブラウザーなどへ、別のプロセスへの問い合わせを 100ms ごとに送らないように）。
///
/// 「打ち始めたときだけ」では、入力欄をクリックしたかを入力位置で見分けるので、マウスの横に
/// 出すときも調べる。
fn needs_accessible_caret(params: &Params) -> bool {
    (params.flash && params.position == Position::Caret)
        || (params.badge_enabled
            && (params.badge == Badge::Caret || params.badge_when == BadgeWhen::Typing))
}

/// 前面ウィンドウのフォーカス先の IME 状態を調べる。取れなければ `None`。`accessible` が真なら、
/// Windows のキャレットを使わないアプリの入力位置も、アクセシビリティの情報から調べる。
unsafe fn query_foreground_ime(accessible: bool) -> Option<Observed> {
    let foreground = GetForegroundWindow();
    if foreground.is_invalid() {
        return None;
    }

    let mut pid = 0u32;
    let thread_id = GetWindowThreadProcessId(foreground, Some(&mut pid));
    // 自分自身のウィンドウは対象外。
    if thread_id == 0 || pid == GetCurrentProcessId() {
        return None;
    }

    // 日本語の入力方式のときだけ表示する（韓国語・中国語の入力方式では「あ」「A」が当てはまらない）。
    const LANG_JAPANESE: usize = 0x0411;
    // 0 は「分からない」（コンソールのウィンドウなど）。そのときは表示をやめない。
    let layout = GetKeyboardLayout(thread_id).0 as usize & 0xFFFF;
    if layout != 0 && layout != LANG_JAPANESE {
        return None;
    }

    // フォーカス先（入力欄）と入力位置を取る。フォーカス先が取れなければ前面ウィンドウそのもの。
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let have_info = GetGUIThreadInfo(thread_id, &mut info).is_ok();
    let focus = if have_info && !info.hwndFocus.is_invalid() {
        info.hwndFocus
    } else {
        foreground
    };

    let ime_window = ImmGetDefaultIMEWnd(focus);
    if ime_window.is_invalid() {
        return None;
    }

    let open = send_ime_control(ime_window, IMC_GETOPENSTATUS)?;
    let conversion = send_ime_control(ime_window, IMC_GETCONVERSIONMODE)?;
    // 入力位置は、IME の状態を読み取れてから調べる。アクセシビリティの情報は、専用のスレッドで
    // 調べたものを使う（相手が固まっても、この監視を止めないように）。
    let caret = if have_info {
        system_caret_rect(&info)
            .or_else(|| if accessible { cached_accessible_caret(info.hwndFocus, pid) } else { None })
            .filter(|rc| caret_in_window(rc, focus))
    } else {
        None
    };
    Some(Observed {
        focus,
        ime_window,
        open: open != 0,
        conversion: conversion as u32,
        mode: ime_logic::mode_from_status(open != 0, conversion as u32),
        caret,
    })
}

/// 入力位置（キャレット）を画面座標で返す。分からなければ `None`。
///
/// まず Windows のキャレットを見る。それを使わないアプリ（ブラウザーや、その仕組みで作られた
/// アプリ）は、アクセシビリティの情報として入力位置を知らせていることが多いので、そちらも見る。
/// どちらも、入力欄に入力位置があるときだけ取れる（ボタンや本文を選んでいるときは取れない）。
/// その場で問い合わせるので、呼び出すスレッドは COM を初期化しておくこと（入力モードの監視は
/// これを使わず、専用のスレッドで調べた結果を使う）。
pub(crate) unsafe fn caret_rect(info: &GUITHREADINFO) -> Option<RECT> {
    system_caret_rect(info).or_else(|| accessible_caret_rect(info.hwndFocus))
}

/// 入力位置が、フォーカス先のウィンドウの中にあるか。外にあるとき（入力欄が流れて見えなく
/// なったなど）は、入力位置が分からないことにする（ウィンドウや画面の端に印を出さないように）。
/// ウィンドウの位置が取れなければ、中にあることにする。
unsafe fn caret_in_window(caret: &RECT, focus: HWND) -> bool {
    let mut window = RECT::default();
    if GetWindowRect(focus, &mut window).is_err() {
        return true;
    }
    ime_logic::rects_touch(
        (caret.left, caret.top, caret.right, caret.bottom),
        (window.left, window.top, window.right, window.bottom),
    )
}

/// 入力位置をアクセシビリティの情報から調べる、専用のスレッドとのやり取り。
///
/// アクセシビリティの問い合わせ（`WM_GETOBJECT` のあとの `get_accState`・`accLocation`）は
/// 時間を区切れないので、相手のアプリが固まると、問い合わせたスレッドも止まる。そこで監視の
/// スレッドでは調べず、専用のスレッドに頼んで、出た結果を次の監視で使う。専用のスレッドは
/// 終了を待たない（止まっていても、アプリの終了を妨げない）。
struct AccCaret {
    /// 調べてほしいフォーカス先（最新の 1 つだけ。0 は無し）。
    request: isize,
    /// 調べてほしいフォーカス先のプロセス（UI オートメーションで、別のアプリの部品を拾わないため）。
    request_pid: u32,
    /// 最後に調べた結果（フォーカス先・入力位置・調べ終えた時刻）。
    result: Option<(isize, Option<RECT>, u32)>,
    /// フォーカスが編集できる入力欄にあるかを調べてほしい（頼んだ時刻。0 は無し）。
    focus_request: u32,
    /// 最後に調べた結果（頼んだ時刻・編集できる入力欄か）。
    focus_result: Option<(u32, bool)>,
    /// 専用のスレッドを作ったか。
    started: bool,
}

static ACC_CARET: Mutex<AccCaret> = Mutex::new(AccCaret {
    request: 0,
    request_pid: 0,
    result: None,
    focus_request: 0,
    focus_result: None,
    started: false,
});
/// 専用のスレッドに、新しい頼みが来たことを知らせる。
static ACC_CARET_WAKE: Condvar = Condvar::new();

/// `focus` の入力位置を、専用のスレッドで調べた結果から返す。同じフォーカス先の新しい結果が
/// 無ければ `None`（いまは分からないことにする）。あわせて、次の結果を頼んでおく。
fn cached_accessible_caret(focus: HWND, pid: u32) -> Option<RECT> {
    if focus.is_invalid() {
        return None;
    }
    let focus = focus.0 as isize;
    let now = unsafe { GetTickCount() };
    let mut acc = ACC_CARET.lock().unwrap_or_else(|p| p.into_inner());
    start_accessible_thread(&mut acc);
    acc.request = focus;
    acc.request_pid = pid;
    ACC_CARET_WAKE.notify_one();
    match acc.result {
        Some((window, rect, at)) if window == focus && now.wrapping_sub(at) < ACC_RESULT_FRESH_MS => {
            rect
        }
        _ => None,
    }
}

/// 専用のスレッドを、まだなら作る。
fn start_accessible_thread(acc: &mut AccCaret) {
    if acc.started {
        return;
    }
    acc.started = true;
    let spawned = std::thread::Builder::new()
        .name("accessible-caret".into())
        .spawn(accessible_caret_thread);
    if let Err(e) = spawned {
        log::warn!("入力位置を調べるスレッドを開始できませんでした: {e}");
    }
}

/// フォーカスが編集できる入力欄にあるかを、専用のスレッドに調べてもらう（`now` は頼んだ時刻）。
fn request_focus_check(now: u32) {
    let mut acc = ACC_CARET.lock().unwrap_or_else(|p| p.into_inner());
    start_accessible_thread(&mut acc);
    acc.focus_request = now.max(1);
    ACC_CARET_WAKE.notify_one();
}

/// `since` 以後に頼んだ調べで、フォーカスが編集できる入力欄にあると分かったか。
fn focus_editable_since(since: u32) -> bool {
    let acc = ACC_CARET.lock().unwrap_or_else(|p| p.into_inner());
    acc.focus_result.is_some_and(|(at, editable)| {
        // 時刻は約 49 日で 0 に戻るので、差で比べる（頼んだのが押したあとなら、差は小さい）。
        editable && at.wrapping_sub(since) < 60_000
    })
}

/// 入力位置を調べる専用のスレッド。頼まれたフォーカス先を調べ、結果を置く（終了まで動く）。
/// クリックのあとには、フォーカスが編集できる入力欄にあるかも調べる。
fn accessible_caret_thread() {
    // アクセシビリティの情報を受け取るのに COM を使う。UI オートメーションの呼び出し元は
    // マルチスレッドのアパートメントにする（メッセージを回さないスレッドのため）。
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut automation: Option<IUIAutomation> = None;
    // UI オートメーションで調べた入力欄の位置（フォーカス先・位置・調べた時刻）。何度も問い合わせない
    // よう、少しの間は使い回す。
    let mut uia_cache: Option<(isize, Option<RECT>, u32)> = None;
    loop {
        let (focus, pid, focus_request) = {
            let mut acc = ACC_CARET.lock().unwrap_or_else(|p| p.into_inner());
            while acc.request == 0 && acc.focus_request == 0 {
                acc = ACC_CARET_WAKE.wait(acc).unwrap_or_else(|p| p.into_inner());
            }
            (
                std::mem::take(&mut acc.request),
                acc.request_pid,
                std::mem::take(&mut acc.focus_request),
            )
        };
        if (focus != 0 || focus_request != 0) && automation.is_none() {
            automation = unsafe { create_automation() };
        }
        if focus != 0 {
            let mut rect = unsafe { accessible_caret_rect(HWND(focus as *mut core::ffi::c_void)) };
            if rect.is_none() {
                // 入力位置を知らせない入力欄（エクスプローラーの検索欄など）は、UI オートメーションで
                // 入力欄の位置を調べる。
                let now = unsafe { GetTickCount() };
                rect = match uia_cache {
                    Some((window, cached, at))
                        if window == focus && now.wrapping_sub(at) < UIA_CARET_REUSE_MS =>
                    {
                        cached
                    }
                    _ => {
                        let found = automation
                            .as_ref()
                            .and_then(|a| unsafe { uia_input_rect(a, pid) });
                        uia_cache = Some((focus, found, unsafe { GetTickCount() }));
                        found
                    }
                };
            }
            let at = unsafe { GetTickCount() };
            ACC_CARET.lock().unwrap_or_else(|p| p.into_inner()).result = Some((focus, rect, at));
        }
        if focus_request != 0 {
            let editable = automation
                .as_ref()
                .and_then(|a| unsafe { focused_element_is_editable(a) })
                .unwrap_or(false);
            ACC_CARET.lock().unwrap_or_else(|p| p.into_inner()).focus_result =
                Some((focus_request, editable));
        }
    }
}

/// UI オートメーションを使えるようにする。相手が固まっていても長く待たないよう、待つ時間を短くする。
unsafe fn create_automation() -> Option<IUIAutomation> {
    let automation: IUIAutomation =
        match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
            Ok(automation) => automation,
            Err(e) => {
                log::debug!("入力モード: UI オートメーションを使えません: {e}");
                return None;
            }
        };
    if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
        let _ = timeouts.SetConnectionTimeout(500);
        let _ = timeouts.SetTransactionTimeout(500);
    }
    Some(automation)
}

/// UI オートメーションで調べた入力欄の位置を、使い回す時間（ミリ秒）。
const UIA_CARET_REUSE_MS: u32 = 250;

/// フォーカスのある部品が `pid` のアプリの、文字を入力できる欄なら、入力位置（分からなければ
/// 入力欄そのもの）の画面上の四角を返す（UI オートメーションで調べる）。
unsafe fn uia_input_rect(automation: &IUIAutomation, pid: u32) -> Option<RECT> {
    let element = automation.GetFocusedElement().ok()?;
    if element.CurrentProcessId().ok()? as u32 != pid || !element_is_editable(&element)? {
        return None;
    }
    // 入力位置が分かれば、そこ。分からなければ、入力欄の右の端（印を入力欄の右に出す）。
    if let Some(rect) = uia_caret_rect(&element) {
        return Some(rect);
    }
    let bounds = element.CurrentBoundingRectangle().ok()?;
    (bounds.right > bounds.left && bounds.bottom > bounds.top).then_some(RECT {
        left: bounds.right - 1,
        ..bounds
    })
}

/// 入力欄の入力位置を、文字の範囲の機能（TextPattern2）から調べる。
unsafe fn uia_caret_rect(element: &IUIAutomationElement) -> Option<RECT> {
    let pattern = element
        .GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
        .ok()?;
    let mut active = BOOL(0);
    let caret = pattern.GetCaretRange(&mut active).ok()?;
    if let Some(rect) = range_rect(&caret) {
        return Some(RECT { left: rect.left, right: rect.left + 1, ..rect });
    }
    // 幅の無い範囲は四角が返らないことがある。後ろの 1 文字・前の 1 文字に広げて調べる。
    let next = caret.Clone().ok()?;
    if next
        .MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, 1)
        .is_ok_and(|moved| moved == 1)
    {
        if let Some(rect) = range_rect(&next) {
            return Some(RECT { right: rect.left + 1, ..rect });
        }
    }
    let previous = caret.Clone().ok()?;
    if previous
        .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
        .is_ok_and(|moved| moved == -1)
    {
        if let Some(rect) = range_rect(&previous) {
            return Some(RECT { left: rect.right - 1, ..rect });
        }
    }
    None
}

/// 文字の範囲の、最初の四角（画面座標）。
unsafe fn range_rect(range: &IUIAutomationTextRange) -> Option<RECT> {
    let array = range.GetBoundingRectangles().ok()?;
    if array.is_null() {
        return None;
    }
    let rect = (|| {
        let lower = SafeArrayGetLBound(array, 1).ok()?;
        let upper = SafeArrayGetUBound(array, 1).ok()?;
        // 四角 1 つにつき、左・上・幅・高さの 4 つの数。
        if upper - lower + 1 < 4 {
            return None;
        }
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        SafeArrayAccessData(array, &mut data).ok()?;
        let values = std::slice::from_raw_parts(data as *const f64, 4);
        let (left, top, width, height) = (values[0], values[1], values[2], values[3]);
        let _ = SafeArrayUnaccessData(array);
        (height > 0.0).then(|| RECT {
            left: left.round() as i32,
            top: top.round() as i32,
            right: (left + width.max(1.0)).round() as i32,
            bottom: (top + height).round() as i32,
        })
    })();
    let _ = SafeArrayDestroy(array);
    rect
}

/// フォーカスのある部品が、文字を入力できる欄か（UI オートメーションで調べる）。
///
/// 入力位置（キャレット）を Windows に知らせない入力欄（エクスプローラーの検索欄・アドレスバー
/// など）でも、入力欄であることは分かる。読むだけの文字（読み取り専用の欄・ページの本文）は
/// 入力欄に数えない。分からなければ `None`。
unsafe fn focused_element_is_editable(automation: &IUIAutomation) -> Option<bool> {
    let element = automation.GetFocusedElement().ok()?;
    element_is_editable(&element)
}

/// 部品が、文字を入力できる欄か。読み取り専用の欄やページの本文は数えない。
unsafe fn element_is_editable(element: &IUIAutomationElement) -> Option<bool> {
    let control = element.CurrentControlType().ok()?;
    let read_only = element
        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        .ok()
        .and_then(|value| value.CurrentIsReadOnly().ok())
        .map(|read_only| read_only.as_bool());
    Some(if control == UIA_EditControlTypeId {
        read_only != Some(true)
    } else if control == UIA_DocumentControlTypeId || control == UIA_ComboBoxControlTypeId {
        // 文書（ページ全体など）や組み合わせの欄は、書き換えられると分かったときだけ。
        read_only == Some(false)
    } else {
        false
    })
}

/// アクセシビリティの情報（`OBJID_CARET`）から、入力位置を画面座標で返す。
///
/// 相手が固まっていても巻き込まれないよう、問い合わせは時間を区切って送る。呼び出すスレッドは
/// COM を初期化しておくこと。
unsafe fn accessible_caret_rect(focus: HWND) -> Option<RECT> {
    if focus.is_invalid() {
        return None;
    }
    let mut result = 0usize;
    let sent = SendMessageTimeoutW(
        focus,
        WM_GETOBJECT,
        WPARAM(0),
        LPARAM(OBJID_CARET.0 as isize),
        SMTO_ABORTIFHUNG,
        ACC_QUERY_TIMEOUT_MS,
        Some(&mut result),
    );
    if sent.0 == 0 || result == 0 {
        return None;
    }
    let mut object: *mut core::ffi::c_void = std::ptr::null_mut();
    ObjectFromLresult(LRESULT(result as isize), &IAccessible::IID, WPARAM(0), &mut object).ok()?;
    if object.is_null() {
        return None;
    }
    let caret = IAccessible::from_raw(object);
    // 入力欄を選んでいない間は「見えない」と知らせてくる（前の位置が残っていても使わない）。
    const STATE_SYSTEM_INVISIBLE: i32 = 0x8000;
    let hidden = caret
        .get_accState(&VARIANT::from(0i32))
        .ok()
        .and_then(|state| i32::try_from(&state).ok())
        .is_some_and(|state| state & STATE_SYSTEM_INVISIBLE != 0);
    if hidden {
        return None;
    }
    let (mut left, mut top, mut width, mut height) = (0i32, 0i32, 0i32, 0i32);
    caret
        .accLocation(&mut left, &mut top, &mut width, &mut height, &VARIANT::from(0i32))
        .ok()?;
    // 入力位置が無いとき（入力欄を選んでいないとき）は、大きさの無い四角が返る。
    if height <= 0 || width < 0 || (left == 0 && top == 0) {
        return None;
    }
    Some(RECT {
        left,
        top,
        right: left + width.max(1),
        bottom: top + height,
    })
}

/// Windows のキャレットから、入力位置を画面座標で返す。キャレットを使っていないアプリでは `None`。
unsafe fn system_caret_rect(info: &GUITHREADINFO) -> Option<RECT> {
    if info.hwndCaret.is_invalid() {
        return None;
    }
    let rc = info.rcCaret;
    if rc.right <= rc.left && rc.bottom <= rc.top {
        return None;
    }
    let mut top_left = POINT {
        x: rc.left,
        y: rc.top,
    };
    let mut bottom_right = POINT {
        x: rc.right,
        y: rc.bottom,
    };
    if !ClientToScreen(info.hwndCaret, &mut top_left).as_bool()
        || !ClientToScreen(info.hwndCaret, &mut bottom_right).as_bool()
    {
        return None;
    }
    Some(RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    })
}

/// IME ウィンドウへ `WM_IME_CONTROL` を送り、結果を返す。
///
/// 相手が固まっている・権限が上（UIPI で遮断される）などで届かなければ `None`。
unsafe fn send_ime_control(ime_window: HWND, command: usize) -> Option<usize> {
    send_ime_control_with(ime_window, command, 0)
}

/// [`send_ime_control`] に、値（`lParam`）を付けて送る（状態を変えるとき）。
unsafe fn send_ime_control_with(ime_window: HWND, command: usize, value: isize) -> Option<usize> {
    let mut result = 0usize;
    let sent = SendMessageTimeoutW(
        ime_window,
        WM_IME_CONTROL,
        WPARAM(command),
        LPARAM(value),
        SMTO_ABORTIFHUNG,
        QUERY_TIMEOUT_MS,
        Some(&mut result),
    );
    (sent.0 != 0).then_some(result)
}

/// モニターの作業領域と DPI。
unsafe fn monitor_info(monitor: HMONITOR) -> Option<(RECT, u32)> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    let dpi = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() {
        dpi_x
    } else {
        96
    };
    Some((info.rcWork, dpi))
}

/// 表示する四角（位置・大きさ）と、文字の高さ（すべて実際のピクセル）。
struct Placement {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    font_height: i32,
}

/// 表示する位置（左上）と大きさ・文字の高さを決める。
unsafe fn placement(label: &str, caret: Option<RECT>, params: &Params, shown: Shown) -> Option<Placement> {
    // モニターの拡大率と作業領域に合わせた (幅, 高さ, 文字の高さ)。
    let shape = |work: &RECT, dpi: u32| -> (i32, i32, i32) {
        if shown == Shown::Notice {
            let shape = ime_logic::notice_shape(label, dpi, work.right - work.left);
            (shape.width, shape.height, shape.font_height)
        } else {
            // 入力モードは正方形。文字の高さは一辺の 55%。
            let size = ime_logic::scale_for_dpi(params.size as i32, dpi);
            (size, size, size * 55 / 100)
        }
    };
    let near = |point: POINT, below: i32| -> Option<Placement> {
        let (work, dpi) = monitor_info(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST))?;
        let (width, height, font_height) = shape(&work, dpi);
        let gap = ime_logic::scale_for_dpi(NEAR_GAP, dpi);
        let (x, y) = ime_logic::rect_origin_near_point(
            point.x,
            point.y,
            below,
            (work.left, work.top, work.right, work.bottom),
            (width, height),
            gap,
        );
        Some(Placement { x, y, width, height, font_height })
    };

    match (params.position, caret) {
        (Position::Mouse, _) => {
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor).is_ok() {
                // マウスカーソルの絵（およそ 20px）にかからないよう、その下に置く。
                let below = cursor.y + 20;
                if let Some(p) = near(cursor, below) {
                    return Some(p);
                }
            }
        }
        (Position::Caret, Some(rc)) => {
            let point = POINT {
                x: rc.left,
                y: rc.top,
            };
            if let Some(p) = near(point, rc.bottom) {
                return Some(p);
            }
        }
        _ => {}
    }

    // 画面中央（入力位置が取れなかった場合も）。前面（最上位）ウィンドウのあるモニターの
    // 中央に、そのモニターの拡大率で出す。前面ウィンドウ自身の DPI（GetDpiForWindow）は使わない。
    // 高 DPI に対応していないアプリでは拡大率にかかわらず 96 を返し、表示が小さくなるため。
    let foreground = GetForegroundWindow();
    let monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST);
    let (work, dpi) = monitor_info(monitor)?;
    let (width, height, font_height) = shape(&work, dpi);
    let (x, y) = ime_logic::centered_origin(
        (work.left, work.top, work.right, work.bottom),
        (width, height),
    );
    Some(Placement { x, y, width, height, font_height })
}

/// 文字（入力モードやお知らせ）を表示する。
unsafe fn show(label: &'static str, caret: Option<RECT>, params: &Params, shown: Shown) {
    let Some(Placement { x, y, width, height, font_height }) = placement(label, caret, params, shown)
    else {
        return;
    };
    let mut timing = params.timing;
    if shown == Shown::Notice {
        timing.hold_ms = ime_logic::notice_hold_ms(label, timing.hold_ms);
    }
    let alpha = ime_logic::opacity_to_alpha(params.opacity);

    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(state) = s.as_mut() else { return };

        // 高さが変わったときだけフォントを作り直す。
        if state.font.map(|(_, h)| h) != Some(font_height) {
            if let Some((old, _)) = state.font.take() {
                let _ = DeleteObject(old);
            }
            let font = CreateFontW(
                -font_height,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                ANTIALIASED_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Yu Gothic UI"),
            );
            if !font.is_invalid() {
                state.font = Some((font, font_height));
            }
        }

        state.size = (width, height);
        state.showing = Some(Showing {
            label,
            started: Instant::now(),
            timing,
            alpha,
            theme: params.theme,
            forced: shown != Shown::Mode,
        });
        let hwnd = state.hwnd;

        let radius = height / 4;
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
        // SetWindowRgn が成功すると、リージョンの所有権はウィンドウへ移る（削除しない）。
        SetWindowRgn(hwnd, region, true);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(hwnd, None, true);
        SetTimer(hwnd, TIMER_ANIM, ANIM_INTERVAL_MS, None);
    });
}

/// フェードの進行。保持時間の間はそのまま、続いて薄くして消す。
unsafe fn on_anim() {
    let (hwnd, alpha) = match STATE.with(|s| {
        let s = s.borrow();
        let state = s.as_ref()?;
        let showing = state.showing?;
        let elapsed = showing.started.elapsed().as_millis() as u64;
        let Timing { hold_ms, fade_ms } = showing.timing;
        Some((
            state.hwnd,
            ime_logic::alpha_at(elapsed, hold_ms, fade_ms, showing.alpha),
        ))
    }) {
        Some(v) => v,
        None => return,
    };

    match alpha {
        Some(a) => {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
        }
        None => hide(),
    }
}

/// 表示を消す。
unsafe fn hide() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(state) = s.as_mut() else { return };
        if state.showing.take().is_some() {
            let _ = KillTimer(state.hwnd, TIMER_ANIM);
            let _ = ShowWindow(state.hwnd, SW_HIDE);
        }
    });
}

/// 角丸の背景とモードの文字を描く。
unsafe fn on_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);

    STATE.with(|s| {
        let s = s.borrow();
        let Some(state) = s.as_ref() else { return };
        let Some(showing) = state.showing else { return };
        let (background, foreground) = showing.theme.colors();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: state.size.0,
            bottom: state.size.1,
        };

        let brush = CreateSolidBrush(COLORREF(background));
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush);

        let old_font = state
            .font
            .map(|(font, _)| SelectObject(hdc, font))
            .unwrap_or(HGDIOBJ::default());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(foreground));
        let mut text: Vec<u16> = showing.label.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut text,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if !old_font.is_invalid() {
            SelectObject(hdc, old_font);
        }
    });

    let _ = EndPaint(hwnd, &ps);
}
