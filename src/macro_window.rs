//! マクロの手順の編集画面。
//!
//! キー割り当て画面で、動作が「マクロ」のときの「手順を編集...」から開く。左に手順の一覧
//! （くり返しの中は字下げする）、右に選んだ手順の内容を出す。右の欄を変えると、その場で
//! 選んだ手順に反映する（書き方に誤りがあるときは元のままにして、赤い文字で知らせる）。
//!
//! 「テスト実行」で今の手順を試し、「記録...」で、キーやクリックの操作を覚えて手順にできる
//! （記録の間はこの画面とキー割り当て画面を隠し、残り時間を画面の隅に出す。Pause キーで終える）。
//! 手順を変える操作は「元に戻す」（Ctrl+Z）で取り消せる。
//!
//! 呼び出し元の画面のスレッドで動き、閉じるまで戻らない（その間、呼び出し元の画面は
//! 操作できない）。手順の解釈と検証、一覧の作り方は [`crate::macros`] にある。

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetSysColorBrush, SetBkMode, SetTextColor, COLOR_BTNFACE, HDC, HFONT,
    TRANSPARENT,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, VK_CONTROL, VK_DELETE, VK_DOWN, VK_RETURN, VK_UP, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetDlgCtrlID, GetDlgItem, GetMessageW, GetWindowLongW,
    GetWindowRect, IsChild, IsDialogMessageW, IsWindow, KillTimer, PostMessageW, PostQuitMessage,
    SendMessageW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowPos,
    SetWindowTextW, ShowWindow, TrackPopupMenuEx, TranslateMessage, DLGC_DEFPUSHBUTTON,
    DLGC_UNDEFPUSHBUTTON, DLGC_WANTALLKEYS, GWL_STYLE, HMENU, HWND_TOPMOST, IDCANCEL, IDOK,
    LWA_ALPHA, MB_ICONINFORMATION, MB_ICONWARNING, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_DPICHANGED, WM_GETDLGCODE, WM_KEYDOWN, WM_QUIT, WM_SETFONT, WM_TIMER, WS_BORDER,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::Settings;
use crate::macros::{
    self, History, MacroStepSetting, MouseButton, MoveMode, RecordOptions, Step, TestState,
    TestWatch, MAX_STEPS,
};
use crate::remap_logic::{Hotkey, KEYS, MODIFIER_KEYS};
use crate::ui::{self, get_text, is_checked, item, set_checked, set_text, show_message, Item, Kind};
use crate::{actions, keyboard, macro_exec, snippets};

// --- コントロールの ID ---
/// 「OK」（Enter は、このボタンにフォーカスがあるときだけ効く）。
const ID_OK: i32 = IDOK.0;
/// 「キャンセル」（Esc と同じ）。
const ID_CANCEL: i32 = IDCANCEL.0;
const ID_LIST: i32 = 801;
const ID_ADD: i32 = 802;
const ID_DUPLICATE: i32 = 803;
const ID_DELETE: i32 = 804;
const ID_UP: i32 = 805;
const ID_DOWN: i32 = 806;
const ID_TEST: i32 = 807;
const ID_RECORD: i32 = 808;
const ID_REC_WAIT: i32 = 809;
const ID_REC_POS: i32 = 810;
const ID_SUMMARY: i32 = 811;
const ID_RUN_HINT: i32 = 812;
const ID_ERROR: i32 = 813;
const ID_KIND_TEXT: i32 = 814;
const ID_UNDO: i32 = 815;
const ID_CHANGE_KIND: i32 = 816;
// キー
const ID_KEY_CTRL: i32 = 820;
const ID_KEY_SHIFT: i32 = 821;
const ID_KEY_ALT: i32 = 822;
const ID_KEY_WIN: i32 = 823;
const ID_KEY_PLUS: i32 = 824;
const ID_KEY_KEY: i32 = 825;
const ID_KEY_HOLD_LABEL: i32 = 826;
const ID_KEY_HOLD: i32 = 827;
const ID_KEY_NOTE: i32 = 828;
// 文字
const ID_TEXT: i32 = 830;
const ID_TEXT_PASTE: i32 = 831;
const ID_TEXT_NOTE: i32 = 832;
// クリック
const ID_CLICK_BUTTON_LABEL: i32 = 840;
const ID_CLICK_BUTTON: i32 = 841;
const ID_CLICK_COUNT_LABEL: i32 = 842;
const ID_CLICK_COUNT: i32 = 843;
const ID_CLICK_HOLD_LABEL: i32 = 844;
const ID_CLICK_HOLD: i32 = 845;
const ID_CLICK_MODS_LABEL: i32 = 846;
const ID_CLICK_CTRL: i32 = 847;
const ID_CLICK_SHIFT: i32 = 848;
const ID_CLICK_ALT: i32 = 849;
const ID_CLICK_WIN: i32 = 850;
const ID_CLICK_NOTE: i32 = 851;
// マウスを動かす
const ID_MOVE_MODE_LABEL: i32 = 860;
const ID_MOVE_MODE: i32 = 861;
const ID_MOVE_X_LABEL: i32 = 862;
const ID_MOVE_X: i32 = 863;
const ID_MOVE_Y_LABEL: i32 = 864;
const ID_MOVE_Y: i32 = 865;
const ID_MOVE_PICK: i32 = 866;
const ID_MOVE_NOTE: i32 = 867;
// ホイール
const ID_WHEEL_LABEL: i32 = 870;
const ID_WHEEL: i32 = 871;
const ID_WHEEL_NOTE: i32 = 872;
// 待つ
const ID_WAIT_LABEL: i32 = 875;
const ID_WAIT: i32 = 876;
const ID_WAIT_NOTE: i32 = 877;
// プログラムを開く
const ID_RUN_LABEL: i32 = 880;
const ID_RUN: i32 = 881;
const ID_RUN_ARGS_LABEL: i32 = 882;
const ID_RUN_ARGS: i32 = 883;
// 定型文
const ID_SNIPPET_LABEL: i32 = 885;
const ID_SNIPPET: i32 = 886;
const ID_SNIPPET_NOTE: i32 = 887;
// くり返し（ここから）
const ID_LOOP_LABEL: i32 = 890;
const ID_LOOP: i32 = 891;
const ID_LOOP_NOTE: i32 = 892;
/// 欄の無い手順の説明。
const ID_PLAIN_NOTE: i32 = 895;

/// 「追加」のメニューの項目（[`macros::STEP_KINDS`] の順に、この値から）。
const MENU_ADD_BASE: usize = 1000;
/// 「追加」のメニューの「先頭に追加」の項目（並びは同じ）。
const MENU_TOP_BASE: usize = 1100;

/// 記録が終わったことを、キーボードフックから知らせてもらうメッセージ。
const WM_APP_RECORDED: u32 = WM_APP + 62;
/// 記録を始める前の待ち（画面が隠れるのを待つ）。
const TIMER_RECORD_START: usize = 1;
/// 記録の終わりの知らせが来なかったときに備えた、念のための時間切れ。
const TIMER_RECORD_GUARD: usize = 2;
/// 「いまの位置を入れる」の秒読み。
const TIMER_COUNTDOWN: usize = 3;
/// テスト実行が終わったかを見る。
const TIMER_TEST: usize = 4;
/// 記録の残り時間の表示を書き直す。
const TIMER_RECORD_NOTICE: usize = 5;
const RECORD_START_DELAY_MS: u32 = 800;
/// 記録はフックの側で 120 秒で終わる。知らせが来なければ、少し余裕を見て画面を戻す。
const RECORD_GUARD_MS: u32 = 125_000;
/// 記録の長さの上限（`keyboard` の側の上限と同じ。残り時間の表示に使う）。
const RECORD_LIMIT_MS: u32 = 120_000;
/// 「いまの位置を入れる」で、位置を読むまでの秒数。
const COUNTDOWN_SECONDS: u32 = 3;

/// `EN_CHANGE`（入力欄の文字が変わった通知コード）。
const EN_CHANGE: u32 = 0x0300;
/// `LBN_DBLCLK`（一覧の行をダブルクリックした通知コード）。
const LBN_DBLCLK: u32 = 2;

/// `EM_CANUNDO`（入力欄に、元に戻せる書き換えがあるか）。
const EM_CANUNDO: u32 = 0x00C6;
/// `SS_CENTER`（文字を左右の中央にそろえる）。
const SS_CENTER: u32 = 0x0001;
/// `SS_CENTERIMAGE`（1 行の文字を上下の中央にそろえる）。
const SS_CENTERIMAGE: u32 = 0x0200;

/// 画面の中身の大きさ（96 DPI 基準）。
const CLIENT_W: i32 = 760;
const CLIENT_H: i32 = 504;

/// クリックの回数の選択肢（1〜3 回）。
const CLICK_COUNTS: [&str; 3] = ["1 回", "2 回（ダブルクリック）", "3 回（トリプルクリック）"];

/// 画面の構成。並び順がそのまま Tab キーで移る順になる。
const ITEMS: &[Item] = &[
    item(900, Kind::Label, "手順（上から順に実行します）", 12, 8, 356, 22),
    item(ID_LIST, Kind::ListBox, "", 12, 30, 356, 346),
    item(902, Kind::Label, "Delete 削除　Ctrl+↑↓ 移動　Enter 内容へ　Ctrl+Z 戻す", 12, 379, 356, 22),
    item(ID_ADD, Kind::Button, "追加(&A)...", 12, 406, 68, 28),
    item(ID_DUPLICATE, Kind::Button, "複製(&C)", 84, 406, 68, 28),
    item(ID_DELETE, Kind::Button, "削除(&D)", 156, 406, 68, 28),
    item(ID_UP, Kind::Button, "上へ(&U)", 228, 406, 68, 28),
    item(ID_DOWN, Kind::Button, "下へ(&W)", 300, 406, 68, 28),
    item(ID_UNDO, Kind::Button, "元に戻す(&Z)", 380, 406, 110, 28),
    // 選んだ手順の内容
    item(901, Kind::Group, "手順の内容", 380, 8, 368, 392),
    item(ID_KIND_TEXT, Kind::Label, "", 392, 30, 208, 24),
    item(ID_CHANGE_KIND, Kind::Button, "種類を変える(&K)...", 604, 28, 132, 28),
    // キー
    item(ID_KEY_CTRL, Kind::Check, "Ctrl", 392, 62, 52, 22),
    item(ID_KEY_SHIFT, Kind::Check, "Shift", 446, 62, 58, 22),
    item(ID_KEY_ALT, Kind::Check, "Alt", 506, 62, 46, 22),
    item(ID_KEY_WIN, Kind::Check, "Win", 554, 62, 50, 22),
    item(ID_KEY_PLUS, Kind::Label, "+", 606, 61, 14, 24),
    item(ID_KEY_KEY, Kind::Combo, "", 622, 61, 114, 300),
    item(ID_KEY_HOLD_LABEL, Kind::Label, "押している時間（ミリ秒）", 392, 96, 200, 24),
    item(ID_KEY_HOLD, Kind::NumberEdit, "", 596, 96, 80, 24),
    item(ID_KEY_NOTE, Kind::Note, "0 なら、押してすぐに離します。一覧の終わりにある Ctrl や RShift などを選ぶと、その修飾キーだけを押します。", 392, 130, 344, 56),
    // 文字
    item(ID_TEXT, Kind::MultiEdit, "", 392, 58, 344, 170),
    item(ID_TEXT_PASTE, Kind::Check, "一度に貼り付ける（速い。クリップボードを一時的に使う）", 392, 234, 344, 22),
    item(ID_TEXT_NOTE, Kind::Note, "チェックを外すと、1 文字ずつ入力します。{date} は今日の日付、{time} は今の時刻、{datetime} は両方に置き換えます。", 392, 262, 344, 60),
    // クリック
    item(ID_CLICK_BUTTON_LABEL, Kind::Label, "ボタン", 392, 62, 100, 24),
    item(ID_CLICK_BUTTON, Kind::Combo, "", 496, 62, 160, 200),
    item(ID_CLICK_COUNT_LABEL, Kind::Label, "回数", 392, 94, 100, 24),
    item(ID_CLICK_COUNT, Kind::Combo, "", 496, 94, 160, 200),
    item(ID_CLICK_HOLD_LABEL, Kind::Label, "押している時間（ミリ秒）", 392, 126, 200, 24),
    item(ID_CLICK_HOLD, Kind::NumberEdit, "", 596, 126, 80, 24),
    item(ID_CLICK_MODS_LABEL, Kind::Label, "押しながら", 392, 158, 100, 24),
    item(ID_CLICK_CTRL, Kind::Check, "Ctrl", 496, 159, 52, 22),
    item(ID_CLICK_SHIFT, Kind::Check, "Shift", 550, 159, 58, 22),
    item(ID_CLICK_ALT, Kind::Check, "Alt", 610, 159, 46, 22),
    item(ID_CLICK_WIN, Kind::Check, "Win", 658, 159, 52, 22),
    item(ID_CLICK_NOTE, Kind::Note, "いまのマウスの位置でクリックします。位置を決めるときは、前に「マウスを動かす」を入れます。", 392, 192, 344, 56),
    // マウスを動かす
    item(ID_MOVE_MODE_LABEL, Kind::Label, "位置の決め方", 392, 62, 100, 24),
    item(ID_MOVE_MODE, Kind::Combo, "", 496, 62, 160, 200),
    item(ID_MOVE_X_LABEL, Kind::Label, "X", 392, 94, 24, 24),
    item(ID_MOVE_X, Kind::Edit, "", 418, 94, 80, 24),
    item(ID_MOVE_Y_LABEL, Kind::Label, "Y", 512, 94, 24, 24),
    item(ID_MOVE_Y, Kind::Edit, "", 538, 94, 80, 24),
    item(ID_MOVE_PICK, Kind::Button, "いまの位置を入れる", 392, 126, 200, 28),
    item(ID_MOVE_NOTE, Kind::Note, "「画面」は画面の左上からの位置（ピクセル）、「ウィンドウ内」は前面のウィンドウの左上からの位置、「今の位置から」は今のマウスの位置から動かす量です。「いまの位置を入れる」を押すと、3 秒後のマウスの位置を「画面」の位置として入れます。", 392, 162, 344, 96),
    // ホイール
    item(ID_WHEEL_LABEL, Kind::Label, "回す量", 392, 62, 100, 24),
    item(ID_WHEEL, Kind::Edit, "", 496, 62, 80, 24),
    item(ID_WHEEL_NOTE, Kind::Note, "目盛りの数です。上へは正の数、下へは負の数を書きます（例: -3 で下へ 3 目盛り）。", 392, 94, 344, 40),
    // 待つ
    item(ID_WAIT_LABEL, Kind::Label, "待つ時間（秒）", 392, 62, 100, 24),
    item(ID_WAIT, Kind::Edit, "", 496, 62, 80, 24),
    item(ID_WAIT_NOTE, Kind::Note, "0.5 のように小数でも書けます（1 つ 60 秒まで）。", 392, 94, 344, 40),
    // プログラムを開く
    item(ID_RUN_LABEL, Kind::Label, "開くもの（プログラム・ファイル・URL）", 392, 62, 344, 22),
    item(ID_RUN, Kind::Edit, "", 392, 86, 344, 24),
    item(ID_RUN_ARGS_LABEL, Kind::Label, "引数（無ければ空のまま）", 392, 118, 344, 22),
    item(ID_RUN_ARGS, Kind::Edit, "", 392, 142, 344, 24),
    // 定型文を貼り付け
    item(ID_SNIPPET_LABEL, Kind::Label, "定型文の名前", 392, 62, 344, 22),
    item(ID_SNIPPET, Kind::Combo, "", 392, 86, 344, 300),
    item(ID_SNIPPET_NOTE, Kind::Note, "", 392, 118, 344, 40),
    // くり返し（ここから）
    item(ID_LOOP_LABEL, Kind::Label, "くり返す回数", 392, 62, 100, 24),
    item(ID_LOOP, Kind::NumberEdit, "", 496, 62, 80, 24),
    item(ID_LOOP_NOTE, Kind::Note, "この手順から「くり返し（ここまで）」までの手順を、この回数くり返します（1〜1000 回）。", 392, 94, 344, 56),
    // 欄の無い手順
    item(ID_PLAIN_NOTE, Kind::Note, "", 392, 62, 344, 80),
    // 書き方の誤り（赤い文字）
    item(ID_ERROR, Kind::Note, "", 392, 344, 344, 48),
    // 操作ボタン
    item(ID_SUMMARY, Kind::Label, "", 12, 438, 360, 22),
    item(ID_RUN_HINT, Kind::Note, "", 380, 435, 368, 32),
    item(ID_TEST, Kind::Button, "テスト実行(&T)", 12, 468, 110, 28),
    item(ID_RECORD, Kind::Button, "記録(&R)...", 128, 468, 92, 28),
    item(ID_REC_WAIT, Kind::Check, "待ち時間も記録する", 228, 471, 142, 22),
    item(ID_REC_POS, Kind::Check, "クリックの位置も記録する", 374, 471, 180, 22),
    item(ID_OK, Kind::Button, "OK", 578, 468, 82, 28),
    item(ID_CANCEL, Kind::Button, "キャンセル", 666, 468, 82, 28),
];

/// 手順の種類ごとに出すコントロール。
fn panel_ids(kind: &str) -> &'static [i32] {
    match kind {
        "key" => &[
            ID_KEY_CTRL,
            ID_KEY_SHIFT,
            ID_KEY_ALT,
            ID_KEY_WIN,
            ID_KEY_PLUS,
            ID_KEY_KEY,
            ID_KEY_HOLD_LABEL,
            ID_KEY_HOLD,
            ID_KEY_NOTE,
        ],
        "text" => &[ID_TEXT, ID_TEXT_PASTE, ID_TEXT_NOTE],
        "click" => &[
            ID_CLICK_BUTTON_LABEL,
            ID_CLICK_BUTTON,
            ID_CLICK_COUNT_LABEL,
            ID_CLICK_COUNT,
            ID_CLICK_HOLD_LABEL,
            ID_CLICK_HOLD,
            ID_CLICK_MODS_LABEL,
            ID_CLICK_CTRL,
            ID_CLICK_SHIFT,
            ID_CLICK_ALT,
            ID_CLICK_WIN,
            ID_CLICK_NOTE,
        ],
        "move" => &[
            ID_MOVE_MODE_LABEL,
            ID_MOVE_MODE,
            ID_MOVE_X_LABEL,
            ID_MOVE_X,
            ID_MOVE_Y_LABEL,
            ID_MOVE_Y,
            ID_MOVE_PICK,
            ID_MOVE_NOTE,
        ],
        "wheel" => &[ID_WHEEL_LABEL, ID_WHEEL, ID_WHEEL_NOTE],
        "wait" => &[ID_WAIT_LABEL, ID_WAIT, ID_WAIT_NOTE],
        "run" => &[ID_RUN_LABEL, ID_RUN, ID_RUN_ARGS_LABEL, ID_RUN_ARGS],
        "snippet" => &[ID_SNIPPET_LABEL, ID_SNIPPET, ID_SNIPPET_NOTE],
        "loop_start" => &[ID_LOOP_LABEL, ID_LOOP, ID_LOOP_NOTE],
        _ => &[ID_PLAIN_NOTE],
    }
}

/// 右側に出すことのあるコントロールすべて（手順を選び直したときに、いったん隠す）。
const ALL_PANEL_KINDS: [&str; 10] = [
    "key", "text", "click", "move", "wheel", "wait", "run", "snippet", "loop_start", "",
];

/// 右側の、手順の内容を決めるコントロールか（変えたら、選んでいる手順に反映する）。
fn is_panel_input(id: i32) -> bool {
    ALL_PANEL_KINDS.iter().any(|kind| panel_ids(kind).contains(&id)) && id != ID_MOVE_PICK
}

/// Enter で右側へ移るときに、最初に選ぶコントロール。
fn first_input(kind: &str) -> Option<i32> {
    Some(match kind {
        "key" => ID_KEY_KEY,
        "text" => ID_TEXT,
        "click" => ID_CLICK_BUTTON,
        "move" => ID_MOVE_X,
        "wheel" => ID_WHEEL,
        "wait" => ID_WAIT,
        "run" => ID_RUN,
        "snippet" => ID_SNIPPET,
        "loop_start" => ID_LOOP,
        _ => return None,
    })
}

/// 欄の無い手順の説明。
fn plain_note(kind: &str) -> &'static str {
    match kind {
        "paste_plain" => "クリップボードの文字を、書式なしで貼り付けます。",
        "cursor_save" => "いまのマウスの位置を覚えます。あとの「カーソル位置に戻す」で、この位置へ戻します。",
        "cursor_restore" => "マウスを「カーソル位置を覚える」で覚えた位置へ戻します（覚えていなければ何もしません）。",
        "loop_end" => "「くり返し（ここから）」から、ここまでの手順をくり返します。",
        _ => "この種類の手順には対応していません。削除してください。",
    }
}

/// キーの一覧の選択肢の数（[`KEYS`] のあとに [`MODIFIER_KEYS`] を並べる）。
fn key_choice_vk(index: usize) -> u32 {
    KEYS.get(index)
        .or_else(|| MODIFIER_KEYS.get(index.saturating_sub(KEYS.len())))
        .map_or(0, |(_, vk)| *vk)
}

fn key_choice_index(vk: u32) -> usize {
    KEYS.iter()
        .position(|(_, v)| *v == vk)
        .or_else(|| MODIFIER_KEYS.iter().position(|(_, v)| *v == vk).map(|i| i + KEYS.len()))
        .unwrap_or(0)
}

/// 開いている間の状態。
struct Context {
    owner: HWND,
    font: HFONT,
    /// 編集中の手順。
    steps: Vec<MacroStepSetting>,
    /// 開いたときの手順（変えたかどうかを比べる）。
    original: Vec<MacroStepSetting>,
    /// 「OK」で閉じたときの手順。
    result: Option<Vec<MacroStepSetting>>,
    /// 右側の欄に手順を入れている最中（そのときの通知を、書き換えとして扱わない）。
    loading: bool,
    /// 「いまの位置を入れる」の残りの秒数と、始めたときに選んでいた手順の位置。
    countdown: Option<(u32, usize)>,
    /// 記録している最中か（始める前の待ちを含む）。
    recording: bool,
    /// 記録の間に画面の隅へ出す表示と、記録を始めた時刻（始める前は `None`）。
    notice: HWND,
    record_started: Option<u32>,
    /// 「元に戻す」の控え。
    history: History,
    /// 右側の欄に誤りがあって反映していないとき、その欄。
    invalid: Option<i32>,
    /// テスト実行の見張り。
    test: Option<TestWatch>,
    /// 定型文の欄の選択肢の、手順に入れる名前。
    snippet_values: Vec<String>,
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// 操作を記録している（始める前の待ちを含む）編集画面。0 は記録していない。
/// ほかのスレッド（トレイ）から記録を終えるために使う（[`stop_recording`]）。
static RECORDING_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// 操作を記録している最中なら、記録を終えるよう知らせる（トレイから「キー割り当ての編集」を
/// 開いたとき。記録の間は画面が隠れていて、Pause キーの無いキーボードでは止められないため）。
/// 知らせたら真。
pub fn stop_recording() -> bool {
    let window = RECORDING_WINDOW.load(Ordering::SeqCst);
    if window == 0 {
        return false;
    }
    unsafe {
        PostMessageW(
            HWND(window as *mut core::ffi::c_void),
            WM_APP_RECORDED,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

fn with<R>(f: impl FnOnce(&mut Context) -> R) -> Option<R> {
    CONTEXT.with(|c| c.borrow_mut().as_mut().map(f))
}

/// 画面を開いて手順を編集し、「OK」で閉じたら編集した手順を返す。キャンセルなら `None`。
///
/// 戻ったとき、呼び出し元の画面が閉じられている（アプリの終了など）ことがある。
/// 呼び出し元は `IsWindow` で確かめてから使う。
pub unsafe fn edit(owner: HWND, steps: Vec<MacroStepSetting>) -> Option<Vec<MacroStepSetting>> {
    if CONTEXT.with(|c| c.borrow().is_some()) {
        return None;
    }
    let hwnd = ui::create_owned_window(
        w!("AtaiPasteMacroEditor"),
        Some(wnd_proc),
        "マクロの手順の編集",
        owner,
    )?;
    let dpi = ui::fit_dpi(GetDpiForWindow(hwnd), CLIENT_W, CLIENT_H);
    let font = ui::create_ui_font(dpi);
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            owner,
            font,
            original: steps.clone(),
            steps,
            result: None,
            loading: false,
            countdown: None,
            recording: false,
            notice: HWND::default(),
            record_started: None,
            history: History::default(),
            invalid: None,
            test: None,
            snippet_values: Vec::new(),
        })
    });
    ui::create_controls(hwnd, ITEMS, font);
    ui::add_combo_items(
        hwnd,
        ID_KEY_KEY,
        KEYS.iter().chain(MODIFIER_KEYS).map(|(name, _)| *name),
    );
    ui::add_combo_items(hwnd, ID_CLICK_BUTTON, MouseButton::ALL.iter().map(|b| b.label()));
    ui::add_combo_items(hwnd, ID_CLICK_COUNT, CLICK_COUNTS.iter().copied());
    ui::add_combo_items(hwnd, ID_MOVE_MODE, MoveMode::ALL.iter().map(|m| m.label()));
    set_checked(hwnd, ID_REC_WAIT, true);
    // 位置を記録しないと、実行したときのマウスの位置でクリックしてしまい、記録した操作と変わる。
    set_checked(hwnd, ID_REC_POS, true);
    let first = with(|ctx| (!ctx.steps.is_empty()).then_some(0)).flatten();
    refresh_list(hwnd, first);
    ui::place_window(hwnd, dpi, CLIENT_W, CLIENT_H);
    ui::layout(hwnd, ITEMS, dpi);

    let _ = EnableWindow(owner, false);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    ui::focus(hwnd, ID_LIST);

    // 閉じるまでここでメッセージを回す。WM_QUIT を取り出したら、置き直して元のループに任せる。
    let list = GetDlgItem(hwnd, ID_LIST).unwrap_or_default();
    let mut msg = MSG::default();
    while IsWindow(hwnd).as_bool() {
        let ret = GetMessageW(&mut msg, None, 0, 0);
        if ret.0 <= 0 {
            if msg.message == WM_QUIT {
                PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }
        // 一覧での Delete・Ctrl+上下・Enter は、ダイアログの扱い（Enter で OK など）より先に見る。
        if msg.message == WM_KEYDOWN && msg.hwnd == list && on_list_key(hwnd, msg.wParam.0 as u16) {
            continue;
        }
        if on_undo_key(hwnd, &msg) || handle_enter(hwnd, &msg) {
            continue;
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
    let context = CONTEXT.with(|c| c.borrow_mut().take())?;
    let _ = DeleteObject(context.font);
    context.result
}

/// Enter キーの扱い（キー割り当て画面と共通）。ボタンにフォーカスがあれば、そのボタンを押す。
/// 改行を入れる欄や、開いているコンボボックスにはそのまま渡す。それ以外では何もしない（入力の
/// 途中の Enter で、画面を閉じてしまわないように）。扱ったら `true`。
pub unsafe fn handle_enter(hwnd: HWND, msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN
        || msg.wParam.0 != usize::from(VK_RETURN.0)
        || !IsChild(hwnd, msg.hwnd).as_bool()
    {
        return false;
    }
    let code = SendMessageW(
        msg.hwnd,
        WM_GETDLGCODE,
        msg.wParam,
        LPARAM(msg as *const MSG as isize),
    )
    .0 as u32;
    if code & (DLGC_DEFPUSHBUTTON | DLGC_UNDEFPUSHBUTTON) != 0 {
        // 押したままで繰り返し届いた分では押さない（前の確認を閉じた Enter が続いても進まない）。
        if msg.lParam.0 & (1 << 30) == 0 {
            let id = GetDlgCtrlID(msg.hwnd) as usize;
            SendMessageW(hwnd, WM_COMMAND, WPARAM(id), LPARAM(msg.hwnd.0 as isize));
        }
        return true;
    }
    code & DLGC_WANTALLKEYS == 0
}

/// 別の DPI のモニターへ移ったとき（`WM_DPICHANGED`）の処理（キー割り当て画面と共通）。
/// 開くときと同じく、移った先の作業領域に収まる DPI にする。新しいフォントを返す。
pub unsafe fn on_dpi_changed_fitted(
    hwnd: HWND,
    items: &[Item],
    wparam: WPARAM,
    lparam: LPARAM,
    old_font: HFONT,
    (client_w, client_h): (i32, i32),
) -> HFONT {
    let actual = (wparam.0 & 0xFFFF) as u32;
    let dpi = ui::fit_dpi(actual, client_w, client_h);
    let suggested = *(lparam.0 as *const RECT);
    // 勧められた大きさは前の画面の大きさから計算されているので、縮めた分を計算し直す。
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: ui::scale(client_w, dpi),
        bottom: ui::scale(client_h, dpi),
    };
    let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
    let _ = AdjustWindowRectExForDpi(&mut rect, style, false, WINDOW_EX_STYLE::default(), actual);
    let target = RECT {
        left: suggested.left,
        top: suggested.top,
        right: suggested.left + rect.right - rect.left,
        bottom: suggested.top + rect.bottom - rect.top,
    };
    let dpi = WPARAM(dpi as usize | (dpi as usize) << 16);
    ui::on_dpi_changed(hwnd, items, dpi, LPARAM(&target as *const RECT as isize), old_font)
}

/// `Ctrl+Z`: 入力欄に戻せる書き換えがあればその欄に任せ、無ければ手順を元に戻す。扱ったら `true`。
unsafe fn on_undo_key(hwnd: HWND, msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN
        || msg.wParam.0 != usize::from(VK_Z.0)
        || GetKeyState(i32::from(VK_CONTROL.0)) >= 0
        || !IsChild(hwnd, msg.hwnd).as_bool()
        || SendMessageW(msg.hwnd, EM_CANUNDO, WPARAM(0), LPARAM(0)).0 != 0
    {
        return false;
    }
    on_undo(hwnd);
    true
}

/// 「元に戻す」: 1 つ前の手順に戻す。
unsafe fn on_undo(hwnd: HWND) {
    let Some(select) = with(|ctx| {
        let (steps, select) = ctx.history.undo()?;
        ctx.steps = steps;
        Some(select)
    })
    .flatten() else {
        return;
    };
    refresh_list(hwnd, select);
    // 押せなくなったボタンにフォーカスが残らないように。
    ui::focus(hwnd, ID_LIST);
}

/// 手順を変える操作をする。`f` が `Some` を返したら（変えたら）、変える前の手順を控えておく。
unsafe fn change_steps<R>(
    hwnd: HWND,
    f: impl FnOnce(&mut Vec<MacroStepSetting>) -> Option<R>,
) -> Option<R> {
    let select = ui::list_index(hwnd, ID_LIST);
    with(|ctx| {
        let before = ctx.steps.clone();
        let result = f(&mut ctx.steps);
        if result.is_some() {
            ctx.history.record(before, select);
        }
        result
    })
    .flatten()
}

/// 一覧を作り直し、`select` の手順を選んで右側に出す。
unsafe fn refresh_list(hwnd: HWND, select: Option<usize>) {
    let rows = with(|ctx| macros::step_rows(&ctx.steps)).unwrap_or_default();
    ui::set_list_items(hwnd, ID_LIST, &rows, select);
    ui::fit_list_width(hwnd, ID_LIST, &rows);
    show_selected(hwnd);
}

/// 一覧で選んでいる手順を、右側に出す。
unsafe fn show_selected(hwnd: HWND) {
    let index = ui::list_index(hwnd, ID_LIST);
    let step = index.and_then(|i| with(|ctx| ctx.steps.get(i).cloned()).flatten());
    with(|ctx| {
        ctx.loading = true;
        ctx.invalid = None;
        ctx.history.end_edit();
    });
    for kind in ALL_PANEL_KINDS {
        for id in panel_ids(kind) {
            ui::set_visible(hwnd, *id, false);
        }
    }
    set_text(hwnd, ID_ERROR, "");
    match &step {
        Some(step) => {
            let kind = macros::step_kind(step);
            set_text(
                hwnd,
                ID_KIND_TEXT,
                &format!("種類: {}", macros::kind_label(&step.r#type)),
            );
            for id in panel_ids(&kind) {
                ui::set_visible(hwnd, *id, true);
            }
            fill_panel(hwnd, &kind, step);
        }
        None => {
            set_text(hwnd, ID_KIND_TEXT, "");
            set_text(
                hwnd,
                ID_PLAIN_NOTE,
                "左の一覧で手順を選ぶと、ここで内容を変えられます。手順は「追加」か「記録」で入れます。",
            );
            ui::set_visible(hwnd, ID_PLAIN_NOTE, true);
        }
    }
    with(|ctx| ctx.loading = false);
    let selected = step.is_some();
    for id in [ID_DUPLICATE, ID_DELETE, ID_UP, ID_DOWN] {
        ui::set_enabled(hwnd, id, selected);
    }
    // くり返しの印は、組が崩れるので種類を変えられない。
    let changeable = step.is_some_and(|s| !macros::is_loop_kind(&macros::step_kind(&s)));
    ui::set_visible(hwnd, ID_CHANGE_KIND, selected);
    ui::set_enabled(hwnd, ID_CHANGE_KIND, changeable);
    update_summary(hwnd);
}

/// 下のまとめと、「元に戻す」を押せるかを書き直す。
unsafe fn update_summary(hwnd: HWND) {
    let summary = with(|ctx| macros::editor_summary(&ctx.steps)).unwrap_or_default();
    set_text(hwnd, ID_SUMMARY, &summary);
    ui::set_enabled(hwnd, ID_UNDO, with(|ctx| ctx.history.can_undo()).unwrap_or(false));
}

/// 手順の内容を右側の欄に入れる。
unsafe fn fill_panel(hwnd: HWND, kind: &str, step: &MacroStepSetting) {
    match kind {
        "key" => {
            let hotkey = Hotkey::parse(step.value.trim()).unwrap_or(Hotkey::NONE);
            set_checked(hwnd, ID_KEY_CTRL, hotkey.ctrl);
            set_checked(hwnd, ID_KEY_SHIFT, hotkey.shift);
            set_checked(hwnd, ID_KEY_ALT, hotkey.alt);
            set_checked(hwnd, ID_KEY_WIN, hotkey.win);
            ui::set_combo_index(hwnd, ID_KEY_KEY, key_choice_index(hotkey.vk));
            set_text(hwnd, ID_KEY_HOLD, &step.hold_ms.to_string());
        }
        "text" => {
            // 複数行の欄は改行を \r\n で渡す。
            set_text(hwnd, ID_TEXT, &step.value.replace("\r\n", "\n").replace('\n', "\r\n"));
            set_checked(hwnd, ID_TEXT_PASTE, !step.input.trim().eq_ignore_ascii_case("keys"));
        }
        "click" => {
            let button = MouseButton::from_name(&step.button).unwrap_or(MouseButton::Left);
            let index = MouseButton::ALL.iter().position(|b| *b == button).unwrap_or(0);
            ui::set_combo_index(hwnd, ID_CLICK_BUTTON, index);
            ui::set_combo_index(hwnd, ID_CLICK_COUNT, (step.count.clamp(1, 3) - 1) as usize);
            set_text(hwnd, ID_CLICK_HOLD, &step.hold_ms.to_string());
            let mods = macros::parse_mods(&step.mods).unwrap_or(Hotkey::NONE);
            set_checked(hwnd, ID_CLICK_CTRL, mods.ctrl);
            set_checked(hwnd, ID_CLICK_SHIFT, mods.shift);
            set_checked(hwnd, ID_CLICK_ALT, mods.alt);
            set_checked(hwnd, ID_CLICK_WIN, mods.win);
        }
        "move" => {
            let mode = MoveMode::from_name(&step.mode).unwrap_or(MoveMode::Screen);
            let index = MoveMode::ALL.iter().position(|m| *m == mode).unwrap_or(0);
            ui::set_combo_index(hwnd, ID_MOVE_MODE, index);
            set_text(hwnd, ID_MOVE_X, &step.x.to_string());
            set_text(hwnd, ID_MOVE_Y, &step.y.to_string());
        }
        "wheel" => set_text(hwnd, ID_WHEEL, &step.amount.to_string()),
        "wait" => set_text(hwnd, ID_WAIT, &macros::format_seconds(u64::from(step.ms))),
        "run" => {
            set_text(hwnd, ID_RUN, &step.value);
            set_text(hwnd, ID_RUN_ARGS, &step.args);
        }
        "snippet" => fill_snippets(hwnd, &step.value),
        "loop_start" => set_text(hwnd, ID_LOOP, &step.count.to_string()),
        other => set_text(hwnd, ID_PLAIN_NOTE, plain_note(other)),
    }
}

/// 定型文の欄に、いまある定型文の名前を並べ、`current` を選ぶ（この画面を開いている間に足した
/// 定型文も選べるように、出すたびに読み直す）。
unsafe fn fill_snippets(hwnd: HWND, current: &str) {
    let list = Settings::load().snippets;
    let names: Vec<String> = list.iter().map(snippets::display_name).collect();
    let found = snippets::find_by_name(&list, current).map(snippets::display_name);
    let (choices, index) = macros::snippet_choices(&names, current, found.as_deref());
    ui::add_combo_items(hwnd, ID_SNIPPET, choices.iter().map(|(label, _)| label.as_str()));
    // 選ぶものが無ければ、選んでいない状態のままにする。
    if let Some(index) = index {
        ui::set_combo_index(hwnd, ID_SNIPPET, index);
    }
    with(|ctx| ctx.snippet_values = choices.into_iter().map(|(_, value)| value).collect());
    let note = if names.is_empty() {
        "定型文がまだありません。先に定型文の画面で作ってください。"
    } else {
        "定型文の画面で作った定型文から選びます。"
    };
    set_text(hwnd, ID_SNIPPET_NOTE, note);
}

/// 右側の欄を読んで、手順にする（`base` の種類のまま）。読めなければ、直す欄と理由を返す。
unsafe fn read_panel(
    hwnd: HWND,
    kind: &str,
    base: &MacroStepSetting,
) -> Result<MacroStepSetting, (i32, String)> {
    let hold = |id: i32| {
        macros::parse_ms(&get_text(hwnd, id), macros::MAX_HOLD_MS).ok_or_else(|| {
            (id, format!("押している時間は 0〜{} のミリ秒で書いてください", macros::MAX_HOLD_MS))
        })
    };
    let step = match kind {
        "key" => {
            let hotkey = Hotkey {
                ctrl: is_checked(hwnd, ID_KEY_CTRL),
                shift: is_checked(hwnd, ID_KEY_SHIFT),
                alt: is_checked(hwnd, ID_KEY_ALT),
                win: is_checked(hwnd, ID_KEY_WIN),
                vk: key_choice_vk(ui::combo_index(hwnd, ID_KEY_KEY).unwrap_or(0)),
            };
            MacroStepSetting {
                value: hotkey.format(),
                hold_ms: hold(ID_KEY_HOLD)?,
                ..base.clone()
            }
        }
        "text" => MacroStepSetting {
            value: get_text(hwnd, ID_TEXT).replace("\r\n", "\n"),
            input: if is_checked(hwnd, ID_TEXT_PASTE) { "paste" } else { "keys" }.to_string(),
            ..base.clone()
        },
        "click" => {
            let button = MouseButton::ALL
                [ui::combo_index(hwnd, ID_CLICK_BUTTON).unwrap_or(0).min(MouseButton::ALL.len() - 1)];
            let mods = Hotkey {
                ctrl: is_checked(hwnd, ID_CLICK_CTRL),
                shift: is_checked(hwnd, ID_CLICK_SHIFT),
                alt: is_checked(hwnd, ID_CLICK_ALT),
                win: is_checked(hwnd, ID_CLICK_WIN),
                vk: 0,
            };
            MacroStepSetting {
                button: button.name().to_string(),
                count: ui::combo_index(hwnd, ID_CLICK_COUNT).unwrap_or(0).min(2) as u32 + 1,
                hold_ms: hold(ID_CLICK_HOLD)?,
                mods: macros::format_mods(&mods),
                ..base.clone()
            }
        }
        "move" => {
            let mode = MoveMode::ALL
                [ui::combo_index(hwnd, ID_MOVE_MODE).unwrap_or(0).min(MoveMode::ALL.len() - 1)];
            let coord = |id: i32, name: &str| {
                macros::parse_int(&get_text(hwnd, id))
                    .ok_or_else(|| (id, format!("{name} は整数で書いてください（例: 100、-20）")))
            };
            MacroStepSetting {
                mode: mode.name().to_string(),
                x: coord(ID_MOVE_X, "X")?,
                y: coord(ID_MOVE_Y, "Y")?,
                ..base.clone()
            }
        }
        "wheel" => MacroStepSetting {
            amount: macros::parse_int(&get_text(hwnd, ID_WHEEL))
                .ok_or_else(|| (ID_WHEEL, "回す量は整数で書いてください（上へは正の数、下へは負の数）".to_string()))?,
            ..base.clone()
        },
        "wait" => MacroStepSetting {
            ms: macros::parse_seconds(&get_text(hwnd, ID_WAIT))
                .ok_or_else(|| (ID_WAIT, "待つ時間は秒で書いてください（例: 1、0.5）".to_string()))?,
            ..base.clone()
        },
        "run" => MacroStepSetting {
            value: get_text(hwnd, ID_RUN),
            args: get_text(hwnd, ID_RUN_ARGS),
            ..base.clone()
        },
        "snippet" => MacroStepSetting {
            value: ui::combo_index(hwnd, ID_SNIPPET)
                .and_then(|i| with(|ctx| ctx.snippet_values.get(i).cloned()).flatten())
                .unwrap_or_default(),
            ..base.clone()
        },
        "loop_start" => MacroStepSetting {
            count: macros::parse_ms(&get_text(hwnd, ID_LOOP), macros::MAX_LOOP_COUNT)
                .ok_or_else(|| {
                    (ID_LOOP, format!("くり返す回数は 1〜{} で書いてください", macros::MAX_LOOP_COUNT))
                })?,
            ..base.clone()
        },
        _ => base.clone(),
    };
    Step::from_setting(&step).map_err(|e| (first_input(kind).unwrap_or(ID_LIST), e))?;
    Ok(step)
}

/// 右側の欄が変わったとき: 読めれば選んでいる手順に反映し、読めなければ元のままにして知らせる。
unsafe fn on_panel_changed(hwnd: HWND) {
    if with(|ctx| ctx.loading).unwrap_or(true) {
        return;
    }
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let Some(base) = with(|ctx| ctx.steps.get(index).cloned()).flatten() else {
        return;
    };
    match read_panel(hwnd, &macros::step_kind(&base), &base) {
        Ok(step) => {
            set_text(hwnd, ID_ERROR, "");
            with(|ctx| ctx.invalid = None);
            if step == base {
                return;
            }
            let rows = with(|ctx| {
                ctx.history.before_edit(&ctx.steps, index);
                ctx.steps[index] = step;
                macros::step_rows(&ctx.steps)
            })
            .unwrap_or_default();
            if let Some(row) = rows.get(index) {
                ui::set_list_item(hwnd, ID_LIST, index, row);
            }
            ui::fit_list_width(hwnd, ID_LIST, &rows);
            update_summary(hwnd);
        }
        Err((id, e)) => {
            with(|ctx| ctx.invalid = Some(id));
            set_text(
                hwnd,
                ID_ERROR,
                &format!("{}。直すまでは、前の内容のままです。", e.trim_end_matches('。')),
            );
        }
    }
}

/// 右側の、最初に入力する欄へ移る。
unsafe fn focus_panel(hwnd: HWND) {
    let kind = ui::list_index(hwnd, ID_LIST)
        .and_then(|i| with(|ctx| ctx.steps.get(i).map(macros::step_kind)).flatten());
    if let Some(id) = kind.as_deref().and_then(first_input) {
        ui::focus(hwnd, id);
    }
}

/// 一覧でのキー操作。扱ったら `true`。
unsafe fn on_list_key(hwnd: HWND, vk: u16) -> bool {
    let ctrl = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
    match vk {
        v if v == VK_DELETE.0 => on_delete(hwnd),
        v if v == VK_UP.0 && ctrl => on_move(hwnd, true),
        v if v == VK_DOWN.0 && ctrl => on_move(hwnd, false),
        v if v == VK_RETURN.0 => focus_panel(hwnd),
        _ => return false,
    }
    true
}

/// 手順の種類のメニューを `button` の下に出し、選んだ種類と「先頭に追加」かを返す。
/// 種類を変えるとき（`adding` が偽）は、くり返しの印と「先頭に追加」は出さない。
unsafe fn choose_kind(hwnd: HWND, button: i32, adding: bool) -> Option<(&'static str, bool)> {
    let menu = CreatePopupMenu().ok()?;
    let fill = |menu: HMENU, base: usize| {
        for (i, (kind, label)) in macros::STEP_KINDS.iter().enumerate() {
            if !adding && macros::is_loop_kind(kind) {
                continue;
            }
            // 欄の無い手順と、くり返しの前に区切りを入れる。
            if matches!(*kind, "paste_plain" | "loop_start") {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, base + i, &HSTRING::from(*label));
        }
    };
    fill(menu, MENU_ADD_BASE);
    if adding {
        if let Ok(top) = CreatePopupMenu() {
            fill(top, MENU_TOP_BASE);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            // 親のメニューを消すと、一緒に消える。
            let _ = AppendMenuW(menu, MF_POPUP, top.0 as usize, w!("先頭に追加"));
        }
    }
    let mut rect = RECT::default();
    if let Ok(button) = GetDlgItem(hwnd, button) {
        let _ = GetWindowRect(button, &mut rect);
    }
    let chosen = TrackPopupMenuEx(
        menu,
        (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0,
        rect.left,
        rect.bottom,
        hwnd,
        None,
    )
    .0 as usize;
    let _ = DestroyMenu(menu);
    let top = chosen >= MENU_TOP_BASE;
    let index = chosen.checked_sub(if top { MENU_TOP_BASE } else { MENU_ADD_BASE })?;
    macros::STEP_KINDS.get(index).map(|(kind, _)| (*kind, top))
}

/// 「追加」: 選んだ種類の手順を、選んでいる手順の下（「先頭に追加」なら一覧の先頭）に入れる。
unsafe fn on_add(hwnd: HWND) {
    if with(|ctx| ctx.steps.len()).unwrap_or(0) >= MAX_STEPS {
        show_message(hwnd, &format!("手順は {MAX_STEPS} 個までです。"), MB_ICONWARNING);
        return;
    }
    let Some((kind, top)) = choose_kind(hwnd, ID_ADD, true) else {
        return;
    };
    let at = if top {
        0
    } else {
        ui::list_index(hwnd, ID_LIST).map_or(usize::MAX, |i| i + 1)
    };
    let added = change_steps(hwnd, |steps| {
        let at = at.min(steps.len());
        (macros::insert_steps(steps, at, vec![macros::default_step(kind)]) > 0).then_some(at)
    });
    if let Some(at) = added {
        refresh_list(hwnd, Some(at));
        focus_panel(hwnd);
    }
}

/// 「種類を変える」: 選んでいる手順を、選んだ種類の手順（内容は初期値）にする。
unsafe fn on_change_kind(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let Some((kind, _)) = choose_kind(hwnd, ID_CHANGE_KIND, false) else {
        return;
    };
    if change_steps(hwnd, |steps| macros::change_kind(steps, index, kind).then_some(())).is_some() {
        refresh_list(hwnd, Some(index));
        focus_panel(hwnd);
    }
}

/// 「複製」: 選んでいる手順（くり返しなら組ごと）を複製する。
unsafe fn on_duplicate(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    match change_steps(hwnd, |steps| macros::duplicate_step(steps, index)) {
        Some(at) => refresh_list(hwnd, Some(at)),
        None => show_message(
            hwnd,
            &format!("手順は {MAX_STEPS} 個までのため、複製できません。"),
            MB_ICONWARNING,
        ),
    }
}

/// 「削除」: 選んでいる手順を消す（くり返しの印なら、組になる印も消す）。
unsafe fn on_delete(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let next = change_steps(hwnd, |steps| Some(macros::delete_step(steps, index))).flatten();
    refresh_list(hwnd, next);
    if next.is_none() {
        // 押せなくなったボタンにフォーカスが残らないように。
        ui::focus(hwnd, ID_LIST);
    }
}

/// 「上へ」「下へ」: 選んでいる手順を動かす。
unsafe fn on_move(hwnd: HWND, up: bool) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    if let Some(to) = change_steps(hwnd, |steps| macros::move_step(steps, index, up)) {
        refresh_list(hwnd, Some(to));
    }
}

/// 手順を検証する。誤りがあれば知らせて、その手順を選び、`None` を返す。右側の欄が誤りのまま
/// （赤い文字が出ている）なら、その欄に移る（前の内容のまま進めてしまわないように）。
unsafe fn compile_or_report(hwnd: HWND) -> Option<Vec<Step>> {
    if let Some(id) = with(|ctx| ctx.invalid).flatten() {
        ui::focus(hwnd, id);
        return None;
    }
    let steps = with(|ctx| ctx.steps.clone()).unwrap_or_default();
    match macros::compile_steps(&steps) {
        Ok(steps) => Some(steps),
        Err(e) => {
            show_message(hwnd, &format!("{}。", e.trim_end_matches('。')), MB_ICONWARNING);
            if let Some(index) = macros::error_step_index(&e).filter(|i| *i < steps.len()) {
                refresh_list(hwnd, Some(index));
                focus_panel(hwnd);
            } else {
                ui::focus(hwnd, ID_LIST);
            }
            None
        }
    }
}

/// 「テスト実行」: 今の手順を、少し待ってから実行する。
unsafe fn on_test(hwnd: HWND) {
    let Some(steps) = compile_or_report(hwnd) else {
        return;
    };
    // 実行中は受け付けられない（前のテスト実行が、まだ始まっていないときも）。
    if actions::macro_running() || with(|ctx| ctx.test.is_some()).unwrap_or(false) {
        show_message(
            hwnd,
            "ほかのマクロを実行しています。終わってから、もう一度押してください（Esc で中止できます）。",
            MB_ICONWARNING,
        );
        return;
    }
    actions::run_macro_test(steps);
    with(|ctx| ctx.test = Some(TestWatch::default()));
    SetTimer(hwnd, TIMER_TEST, macros::TEST_WATCH_MS, None);
}

/// テスト実行の様子を見て、案内を書き直す。
unsafe fn on_test_timer(hwnd: HWND) {
    let running = actions::macro_running();
    let delay = macro_exec::TEST_DELAY.as_millis() as u32;
    let Some(state) = with(|ctx| ctx.test.as_mut().map(|t| t.tick(running, delay))).flatten() else {
        let _ = KillTimer(hwnd, TIMER_TEST);
        return;
    };
    let text = match state {
        // 受け付けられたと分かるまでは出さない。
        TestState::Waiting if !running => return,
        TestState::Waiting => {
            "2 秒後に実行。入力先をクリックしてください（この画面のままなら実行しません。Esc で中止）。"
        }
        TestState::Running => "実行しています（Esc で中止）。",
        TestState::Finished => {
            "テスト実行は終わりました。動かなかったときは、押したあと 2 秒以内に入力先をクリックしてください。"
        }
        TestState::NotStarted => "テスト実行を始められませんでした。もう一度お試しください。",
    };
    if matches!(state, TestState::Finished | TestState::NotStarted) {
        let _ = KillTimer(hwnd, TIMER_TEST);
        with(|ctx| ctx.test = None);
    }
    // 同じ文を書き直して、ちらつかせない。
    if get_text(hwnd, ID_RUN_HINT) != text {
        set_text(hwnd, ID_RUN_HINT, text);
    }
}

/// 「いまの位置を入れる」: 秒読みを始める（終わったらマウスの位置を読む）。
unsafe fn on_pick_position(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    with(|ctx| ctx.countdown = Some((COUNTDOWN_SECONDS, index)));
    set_text(hwnd, ID_MOVE_PICK, &format!("{COUNTDOWN_SECONDS} 秒後に位置を読みます..."));
    SetTimer(hwnd, TIMER_COUNTDOWN, 1000, None);
}

/// 秒読みの 1 秒ごと。0 になったら、マウスの位置を X・Y の欄に入れる。
unsafe fn on_countdown(hwnd: HWND) {
    let Some(Some((left, index))) = with(|ctx| {
        ctx.countdown = ctx.countdown.map(|(left, index)| (left.saturating_sub(1), index));
        ctx.countdown
    }) else {
        let _ = KillTimer(hwnd, TIMER_COUNTDOWN);
        return;
    };
    if left > 0 {
        set_text(hwnd, ID_MOVE_PICK, &format!("{left} 秒後に位置を読みます..."));
        return;
    }
    let _ = KillTimer(hwnd, TIMER_COUNTDOWN);
    with(|ctx| ctx.countdown = None);
    set_text(hwnd, ID_MOVE_PICK, "いまの位置を入れる");
    let mut point = POINT::default();
    if GetCursorPos(&mut point).is_err() {
        return;
    }
    // 秒読みの間に、別の手順を選んでいたら入れない。
    let still_move = ui::list_index(hwnd, ID_LIST) == Some(index)
        && with(|ctx| ctx.steps.get(index).map(macros::step_kind)).flatten().as_deref() == Some("move");
    if !still_move {
        return;
    }
    // 読んだのは画面の位置なので、決め方を「画面」にする。
    with(|ctx| ctx.loading = true);
    ui::set_combo_index(hwnd, ID_MOVE_MODE, 0);
    set_text(hwnd, ID_MOVE_X, &point.x.to_string());
    set_text(hwnd, ID_MOVE_Y, &point.y.to_string());
    with(|ctx| ctx.loading = false);
    on_panel_changed(hwnd);
}

/// 「記録...」: 説明を出し、了解なら画面を隠して、少し待ってから記録を始める。
unsafe fn on_record(hwnd: HWND) {
    if with(|ctx| ctx.steps.len()).unwrap_or(0) >= MAX_STEPS {
        show_message(hwnd, &format!("手順は {MAX_STEPS} 個までです。"), MB_ICONWARNING);
        return;
    }
    let position = if is_checked(hwnd, ID_REC_POS) {
        "クリックは、画面のその位置をクリックする手順になります。"
    } else {
        "クリックの位置は記録しません（実行したときのマウスの位置でクリックします）。"
    };
    let text = format!(
        "記録を始めると、このウィンドウを隠します。そのあと行った操作（キー・クリック）を覚えます。\n\
         {position}\n\n\
         終わるときは Pause キーを押してください（最長 120 秒。残り時間を画面の右下に出します）。\
         Pause キーが無いときは、トレイのメニューから「キー割り当ての編集」を開くと終わります。\n\n\
         記録した手順は、一覧で選んでいる手順の下に入れます。"
    );
    if ui::ask_choice(hwnd, &text, &["記録を始める", "キャンセル"], 0) != Some(0)
        || !IsWindow(hwnd).as_bool()
    {
        return;
    }
    let Some(owner) = with(|ctx| {
        ctx.recording = true;
        ctx.owner
    }) else {
        return;
    };
    RECORDING_WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);
    let _ = ShowWindow(hwnd, SW_HIDE);
    let _ = ShowWindow(owner, SW_HIDE);
    show_notice(hwnd);
    SetTimer(hwnd, TIMER_RECORD_START, RECORD_START_DELAY_MS, None);
}

/// 記録の間の表示を、画面の右下に出す。手前に出すが、フォーカスは取らず、クリックは下のウィンドウへ
/// そのまま通す（記録の邪魔をしない。上をクリックしても、下のアプリへのクリックとして記録される）。
unsafe fn show_notice(hwnd: HWND) {
    let dpi = GetDpiForWindow(hwnd);
    let work = ui::cursor_work_area();
    let (width, height) = (ui::scale(280, dpi), ui::scale(26, dpi));
    let margin = ui::scale(12, dpi);
    let Ok(notice) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        w!("STATIC"),
        w!("まもなく記録を始めます"),
        WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0 | SS_CENTER | SS_CENTERIMAGE),
        work.right - width - margin,
        work.bottom - height - margin,
        width,
        height,
        None,
        None,
        None,
        None,
    ) else {
        // 出せなくても記録はできる。
        log::warn!("記録中の表示を作れませんでした");
        return;
    };
    let _ = SetLayeredWindowAttributes(notice, COLORREF(0), 255, LWA_ALPHA);
    if let Some(font) = with(|ctx| {
        ctx.notice = notice;
        ctx.font
    }) {
        SendMessageW(notice, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    let _ = SetWindowPos(
        notice,
        HWND_TOPMOST,
        work.right - width - margin,
        work.bottom - height - margin,
        width,
        height,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
}

/// 記録の残り時間を書き直す。
unsafe fn update_notice(hwnd: HWND) {
    let Some((notice, Some(started))) = with(|ctx| (ctx.notice, ctx.record_started)) else {
        let _ = KillTimer(hwnd, TIMER_RECORD_NOTICE);
        return;
    };
    if !notice.is_invalid() {
        let elapsed = GetTickCount().wrapping_sub(started);
        let text = HSTRING::from(macros::recording_notice(elapsed, RECORD_LIMIT_MS));
        let _ = SetWindowTextW(notice, &text);
    }
}

/// 記録の間の表示を消す。
unsafe fn close_notice(hwnd: HWND) {
    let _ = KillTimer(hwnd, TIMER_RECORD_NOTICE);
    let notice = with(|ctx| {
        ctx.record_started = None;
        std::mem::take(&mut ctx.notice)
    });
    if let Some(notice) = notice.filter(|n| !n.is_invalid()) {
        let _ = DestroyWindow(notice);
    }
}

/// 画面が隠れたあと: 記録を始める。
unsafe fn start_recording(hwnd: HWND) {
    let _ = KillTimer(hwnd, TIMER_RECORD_START);
    if !with(|ctx| ctx.recording).unwrap_or(false) {
        return;
    }
    keyboard::record_start(hwnd.0 as isize, WM_APP_RECORDED);
    if !keyboard::is_recording() {
        finish_recording(hwnd);
        show_message(hwnd, "操作の記録を始められませんでした。", MB_ICONWARNING);
        return;
    }
    SetTimer(hwnd, TIMER_RECORD_GUARD, RECORD_GUARD_MS, None);
    with(|ctx| ctx.record_started = Some(GetTickCount()));
    update_notice(hwnd);
    SetTimer(hwnd, TIMER_RECORD_NOTICE, 250, None);
}

/// 記録を終え、画面を戻して、覚えた操作を手順にして入れる。
unsafe fn finish_recording(hwnd: HWND) {
    let _ = KillTimer(hwnd, TIMER_RECORD_START);
    let _ = KillTimer(hwnd, TIMER_RECORD_GUARD);
    RECORDING_WINDOW.store(0, Ordering::SeqCst);
    let Some(owner) = with(|ctx| {
        let was = ctx.recording;
        ctx.recording = false;
        was.then_some(ctx.owner)
    })
    .flatten() else {
        return;
    };
    let events = keyboard::record_stop();
    close_notice(hwnd);
    let _ = ShowWindow(owner, SW_SHOW);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let options = RecordOptions {
        // 待ち時間を記録しないときは、どんな間も「待つ」にしない（押したままも記録しない）。
        min_wait_ms: if is_checked(hwnd, ID_REC_WAIT) {
            RecordOptions::default().min_wait_ms
        } else {
            u32::MAX
        },
        include_positions: is_checked(hwnd, ID_REC_POS),
        ..RecordOptions::default()
    };
    let mut steps = macros::events_to_steps(&events, options);
    // 待ち時間の合計には上限があるので、今の手順の分と合わせて収まるよう、記録した待ちを縮める
    // （そのままでは、テスト実行も OK も断られてしまう）。
    let existing = with(|ctx| macros::compile_steps(&ctx.steps).map(|s| macros::total_wait_ms(&s)))
        .and_then(Result::ok)
        .unwrap_or(0);
    let shrunk = macros::fit_waits(&mut steps, macros::MAX_TOTAL_MS.saturating_sub(existing));
    let recorded: Vec<MacroStepSetting> = steps.iter().map(Step::to_setting).collect();
    if recorded.is_empty() {
        show_message(hwnd, "操作が記録されませんでした。", MB_ICONINFORMATION);
        return;
    }
    let total = recorded.len();
    let at = ui::list_index(hwnd, ID_LIST).map_or(usize::MAX, |i| i + 1);
    let Some((at, added)) = change_steps(hwnd, |steps| {
        let at = at.min(steps.len());
        Some((at, macros::insert_steps(steps, at, recorded)))
    }) else {
        return;
    };
    refresh_list(hwnd, Some(at));
    let mut message = format!("記録した操作から、{added} 個の手順を加えました。");
    if added < total {
        message.push_str(&format!(
            "\n手順は {MAX_STEPS} 個までのため、残りの {} 個は加えていません。",
            total - added
        ));
    }
    if shrunk {
        message.push_str(&format!(
            "\n待ち時間の合計は {} 秒までのため、記録した待ち時間を同じ割合で縮めました。",
            macros::format_seconds(macros::MAX_TOTAL_MS)
        ));
    }
    let undo = ui::ask_choice(hwnd, &message, &["このまま使う", "記録を取り消す"], 0) == Some(1);
    if undo && IsWindow(hwnd).as_bool() {
        on_undo(hwnd);
    }
}

/// 「OK」: 手順を検証し、よければ結果にして閉じる。
unsafe fn on_ok(hwnd: HWND) {
    if compile_or_report(hwnd).is_none() {
        return;
    }
    with(|ctx| ctx.result = Some(ctx.steps.clone()));
    close(hwnd);
}

/// 「キャンセル」・閉じるボタン: 変えていれば確かめてから閉じる。
unsafe fn on_cancel(hwnd: HWND) {
    // 誤りがあって反映していない欄も、書きかけの変更として扱う。
    let changed = with(|ctx| ctx.steps != ctx.original || ctx.invalid.is_some()).unwrap_or(false);
    if changed && !ui::ask_danger(hwnd, "変更した手順を保存せずに閉じますか？") {
        return;
    }
    close(hwnd);
}

/// 閉じる。持ち主の画面を先に使えるようにしておく（そうしないと、ほかのアプリが手前に出る）。
unsafe fn close(hwnd: HWND) {
    if let Some(owner) = with(|ctx| ctx.owner) {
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
                (ID_LIST, ui::LBN_SELCHANGE) => show_selected(hwnd),
                (ID_LIST, LBN_DBLCLK) => focus_panel(hwnd),
                (ID_ADD, ui::BN_CLICKED) => on_add(hwnd),
                (ID_CHANGE_KIND, ui::BN_CLICKED) => on_change_kind(hwnd),
                (ID_UNDO, ui::BN_CLICKED) => on_undo(hwnd),
                (ID_DUPLICATE, ui::BN_CLICKED) => on_duplicate(hwnd),
                (ID_DELETE, ui::BN_CLICKED) => on_delete(hwnd),
                (ID_UP, ui::BN_CLICKED) => on_move(hwnd, true),
                (ID_DOWN, ui::BN_CLICKED) => on_move(hwnd, false),
                (ID_MOVE_PICK, ui::BN_CLICKED) => {
                    if with(|ctx| ctx.countdown.is_none()).unwrap_or(false) {
                        on_pick_position(hwnd);
                    }
                }
                (ID_TEST, ui::BN_CLICKED) => on_test(hwnd),
                (ID_RECORD, ui::BN_CLICKED) => on_record(hwnd),
                (ID_OK, ui::BN_CLICKED) => on_ok(hwnd),
                (ID_CANCEL, ui::BN_CLICKED) => on_cancel(hwnd),
                (id, ui::BN_CLICKED | ui::CBN_SELCHANGE | ui::CBN_CLOSEUP | EN_CHANGE)
                    if is_panel_input(id) =>
                {
                    on_panel_changed(hwnd)
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_RECORD_START => start_recording(hwnd),
                TIMER_RECORD_GUARD => finish_recording(hwnd),
                TIMER_COUNTDOWN => on_countdown(hwnd),
                TIMER_TEST => on_test_timer(hwnd),
                TIMER_RECORD_NOTICE => update_notice(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_RECORDED => {
            finish_recording(hwnd);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            // 書き方の誤りは赤い文字で出す。
            let error = GetDlgItem(hwnd, ID_ERROR).unwrap_or_default();
            if !error.is_invalid() && lparam.0 == error.0 as isize {
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetTextColor(hdc, COLORREF(0x0000_00C0));
                SetBkMode(hdc, TRANSPARENT);
                return LRESULT(GetSysColorBrush(COLOR_BTNFACE).0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            on_cancel(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let old = with(|ctx| ctx.font);
            let font = on_dpi_changed_fitted(
                hwnd,
                ITEMS,
                wparam,
                lparam,
                old.unwrap_or_default(),
                (CLIENT_W, CLIENT_H),
            );
            // 文字の大きさが変わるので、一覧の横スクロールの幅を測り直す。
            let rows = with(|ctx| {
                ctx.font = font;
                macros::step_rows(&ctx.steps)
            });
            ui::fit_list_width(hwnd, ID_LIST, &rows.unwrap_or_default());
            LRESULT(0)
        }
        WM_DESTROY => {
            // 記録や秒読みの途中で閉じられたとき（アプリの終了など）は、止めておく。
            let _ = KillTimer(hwnd, TIMER_RECORD_START);
            let _ = KillTimer(hwnd, TIMER_RECORD_GUARD);
            let _ = KillTimer(hwnd, TIMER_COUNTDOWN);
            let _ = KillTimer(hwnd, TIMER_TEST);
            close_notice(hwnd);
            let _ = RECORDING_WINDOW.compare_exchange(
                hwnd.0 as isize,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            let recording = with(|ctx| {
                let was = ctx.recording;
                ctx.recording = false;
                ctx.countdown = None;
                was
            });
            if recording == Some(true) {
                let _ = keyboard::record_stop();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
