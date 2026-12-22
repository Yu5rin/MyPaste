//! キー割り当て画面。
//!
//! トレイメニューの「キー割り当ての編集...」から開く。左に割り当ての一覧、右に選んだ割り当ての
//! 内容を出す。「新規」で書き始め、内容を書いて「追加」で一覧に足す。一覧で選んだ割り当ては、
//! 直すとその場で一覧に反映する（誤りがある間は反映せず、下に赤い文字で知らせる）。「保存して閉じる」を押すと `settings.json` の `hotkeys` に書き込み、
//! メインスレッドへ [`TrayMessage::HotkeysSaved`] を送って、その場で使えるようにする
//! （再起動は要らない）。
//!
//! きっかけは、種類（キー・修飾キーだけ・2 回押し・マウス・文字の入力）を選んで欄で決めるほか、
//! 「キーを押して設定」で実際に押したキー（マウスのボタン）から決められる。動作が「マクロ」の
//! ときは、手順を別の画面（[`crate::macro_window`]）で編集する。
//!
//! 「書き出す...」「読み込む...」で、割り当てをファイル（JSON）に書き出したり、ほかの PC で
//! 書き出したものを読み込んだりできる（読み込んだものも「保存して閉じる」を押すまでは使わない）。
//!
//! 割り当ての解釈と検証は [`crate::hotkey_rules`] にあり、Linux でもテストできる。
//! 画面の部品は設定画面と共通（[`crate::ui`]）。

use std::cell::RefCell;
use std::sync::mpsc::Sender;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetSysColorBrush, SetBkMode, SetTextColor, COLOR_BTNFACE, HDC, HFONT, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetDlgItem, GetMessageW, IsDialogMessageW,
    IsWindow, PostQuitMessage, SetForegroundWindow, ShowWindow, TranslateMessage, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MSG, SW_SHOW, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN,
};

use crate::clip_history;
use crate::config::{self, HotkeyRuleSetting};
use crate::hotkey_rules::{
    self, ActionKind, DoubleKey, Field, ModSides, MouseButtonTrigger, Rule, Trigger, ACTIONS,
    MAX_NAME_CHARS,
};
use crate::macros::{self, MacroStepSetting};
use crate::remap_logic::{self, Hotkey, KEYS};
use crate::text_transform::{self, TRANSFORMS};
use crate::ui::{
    self, combo_index, get_text, is_checked, item, set_checked, set_combo_index, set_text,
    show_message, Item, Kind, SingleWindow, BN_CLICKED, CBN_CLOSEUP, CBN_SELCHANGE, LBN_SELCHANGE,
};
use crate::{keyboard, macro_window, process_picker, TrayMessage};

// --- コントロールの ID ---
// 「保存して閉じる」「キャンセル」は IDOK / IDCANCEL と同じ値（Esc で取りやめられる。Enter は、
// 「保存して閉じる」にフォーカスがあるときだけ効く）。
const ID_SAVE: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_LIST: i32 = 301;
const ID_UP: i32 = 302;
const ID_DOWN: i32 = 303;
const ID_DELETE: i32 = 304;
const ID_ENABLED: i32 = 310;
const ID_CTRL: i32 = 311;
const ID_SHIFT: i32 = 312;
const ID_ALT: i32 = 313;
const ID_WIN: i32 = 314;
const ID_KEY: i32 = 315;
const ID_ACTION: i32 = 316;
const ID_VALUE_LABEL: i32 = 317;
const ID_VALUE: i32 = 318;
const ID_HINT: i32 = 319;
const ID_ARGS: i32 = 321;
const ID_SCOPE: i32 = 322;
const ID_APPS: i32 = 323;
const ID_PICK_APP: i32 = 329;
const ID_ADD: i32 = 324;
const ID_PASTE: i32 = 326;
const ID_EXPORT: i32 = 327;
const ID_IMPORT: i32 = 328;
/// 整え方のチェック（[`TRANSFORMS`] の順に 330〜339）。
const ID_TRANSFORM_FIRST: i32 = 330;
const ID_NEW: i32 = 345;
const ID_NAME: i32 = 350;
const ID_MEMO: i32 = 351;
const ID_DUPLICATE: i32 = 352;
const ID_TRIGGER_KIND: i32 = 353;
const ID_CAPTURE: i32 = 354;
const ID_SIDES: i32 = 355;
const ID_MOUSE: i32 = 356;
const ID_MOD_ALONE: i32 = 357;
const ID_DOUBLE: i32 = 358;
const ID_TYPED: i32 = 359;
const ID_TYPED_END: i32 = 360;
const ID_TRIGGER_TEXT: i32 = 361;
const ID_STEPS_TEXT: i32 = 362;
const ID_EDIT_STEPS: i32 = 363;
const ID_REMAP_CAPTURE: i32 = 364;
/// 「割り当ての内容」の枠（見出しに、何を編集しているかを出す）。
const ID_GROUP: i32 = 401;
/// 下の説明（一覧が空のときは始め方、反映できない誤りがあるときはその理由を赤い文字で出す）。
const ID_NOTE: i32 = 407;
/// キーの組み合わせの「+」。
const ID_PLUS: i32 = 403;
/// 「引数」の見出し。
const ID_ARGS_LABEL: i32 = 405;

/// キーの入力待ちが終わったことを、キーボードフックから知らせてもらうメッセージ。
const WM_APP_CAPTURED: u32 = WM_APP + 61;
/// `EN_CHANGE`（入力欄の文字が変わった通知コード）。
const EN_CHANGE: u32 = 0x0300;

/// 画面の中身の大きさ（96 DPI 基準）。1366×768 の画面を 125% で使っても収まる大きさにする。
const CLIENT_W: i32 = 900;
const CLIENT_H: i32 = 516;

/// 対象アプリの選択肢。
const SCOPES: [&str; 3] = ["すべてのアプリ", "指定したアプリだけ", "指定したアプリ以外"];
const SCOPE_ALL: usize = 0;
const SCOPE_ONLY: usize = 1;
const SCOPE_EXCEPT: usize = 2;

/// きっかけの種類の選択肢。
const TRIGGER_KINDS: [&str; 5] = [
    "キー（組み合わせ）",
    "修飾キーだけ",
    "修飾キーの 2 回押し",
    "マウス",
    "文字の入力",
];
const KIND_KEY: usize = 0;
const KIND_MOD_ALONE: usize = 1;
const KIND_DOUBLE: usize = 2;
const KIND_MOUSE: usize = 3;
const KIND_TYPED: usize = 4;

/// 「修飾キーだけ」の選択肢（画面に出す名前, 仮想キーコード）。
const MOD_ALONE_KEYS: [(&str, u32); 11] = [
    ("LCtrl（左の Ctrl）", 0xA2),
    ("RCtrl（右の Ctrl）", 0xA3),
    ("Ctrl（左右どちらでも）", 0x11),
    ("LShift（左の Shift）", 0xA0),
    ("RShift（右の Shift）", 0xA1),
    ("Shift（左右どちらでも）", 0x10),
    ("LAlt（左の Alt）", 0xA4),
    ("RAlt（右の Alt）", 0xA5),
    ("Alt（左右どちらでも）", 0x12),
    ("LWin（左の Win）", 0x5B),
    ("RWin（右の Win）", 0x5C),
];

/// 「修飾キーの 2 回押し」の選択肢。
const DOUBLE_KEYS: [(&str, DoubleKey); 3] = [
    ("Ctrl", DoubleKey::Ctrl),
    ("Shift", DoubleKey::Shift),
    ("Alt", DoubleKey::Alt),
];

/// 「マウス」の選択肢（[`MouseButtonTrigger::ALL`] の順）。
const MOUSE_NAMES: [&str; 5] = [
    "中ボタン",
    "戻るボタン（X1）",
    "進むボタン（X2）",
    "ホイール上",
    "ホイール下",
];

/// 名前の後ろに付ける、複製した印。
const COPY_SUFFIX: &str = "（コピー）";

/// 画面の構成。並び順がそのまま Tab キーで移る順になる。
const ITEMS: &[Item] = &[
    item(400, Kind::Label, "割り当て（上にあるものが優先）", 12, 8, 330, 22),
    item(ID_LIST, Kind::ListBox, "", 12, 32, 330, 376),
    item(ID_UP, Kind::Button, "上へ(&U)", 12, 416, 62, 28),
    item(ID_DOWN, Kind::Button, "下へ(&W)", 79, 416, 62, 28),
    item(ID_NEW, Kind::Button, "新規(&N)", 146, 416, 62, 28),
    item(ID_DUPLICATE, Kind::Button, "複製(&C)", 213, 416, 62, 28),
    item(ID_DELETE, Kind::Button, "削除(&D)", 280, 416, 62, 28),
    item(ID_EXPORT, Kind::Button, "書き出す(&E)...", 12, 452, 161, 28),
    item(ID_IMPORT, Kind::Button, "読み込む(&I)...", 181, 452, 161, 28),
    // 内容
    item(ID_GROUP, Kind::Group, "割り当ての内容", 354, 8, 534, 438),
    item(ID_ENABLED, Kind::Check, "この割り当てを使う", 366, 30, 170, 22),
    item(408, Kind::Label, "名前（空でもよい）", 544, 29, 120, 24),
    item(ID_NAME, Kind::Edit, "", 668, 29, 208, 24),
    // きっかけ
    item(402, Kind::Label, "きっかけ", 366, 60, 60, 24),
    item(ID_TRIGGER_KIND, Kind::Combo, "", 430, 60, 176, 200),
    item(ID_CAPTURE, Kind::Button, "キーを押して設定", 612, 58, 158, 28),
    item(ID_SIDES, Kind::Check, "左右を区別する", 776, 61, 100, 22),
    // きっかけの種類ごとの欄（同じ行に重ねて置き、種類に合わせて出し分ける）
    item(ID_CTRL, Kind::Check, "Ctrl", 430, 93, 52, 22),
    item(ID_SHIFT, Kind::Check, "Shift", 484, 93, 58, 22),
    item(ID_ALT, Kind::Check, "Alt", 544, 93, 46, 22),
    item(ID_WIN, Kind::Check, "Win", 592, 93, 52, 22),
    item(ID_PLUS, Kind::Label, "+", 646, 92, 14, 24),
    item(ID_KEY, Kind::Combo, "", 662, 92, 214, 300),
    item(ID_MOUSE, Kind::Combo, "", 662, 92, 214, 200),
    item(ID_MOD_ALONE, Kind::Combo, "", 430, 92, 214, 300),
    item(ID_DOUBLE, Kind::Combo, "", 430, 92, 176, 200),
    item(ID_TYPED, Kind::Edit, "", 430, 92, 120, 24),
    item(ID_TYPED_END, Kind::Check, "区切り（Space・Enter・Tab）を打ったときに実行する", 556, 93, 320, 22),
    item(ID_TRIGGER_TEXT, Kind::Label, "", 366, 118, 510, 22),
    // 動作
    item(404, Kind::Label, "動作", 366, 146, 60, 24),
    item(ID_ACTION, Kind::Combo, "", 430, 146, 446, 300),
    item(ID_VALUE_LABEL, Kind::Label, "", 366, 176, 510, 22),
    item(ID_VALUE, Kind::MultiEdit, "", 366, 198, 510, 48),
    // マクロの手順（内容の欄の代わりに出す）
    item(ID_STEPS_TEXT, Kind::Label, "", 366, 200, 336, 24),
    item(ID_EDIT_STEPS, Kind::Button, "手順を編集(&M)...", 712, 198, 164, 28),
    item(ID_HINT, Kind::Note, "", 366, 250, 510, 78),
    // 整え方（「文字を整えて貼り付け」のときだけ、内容の欄と説明の代わりに出す）
    transform_item(0, 366, 198),
    transform_item(1, 366, 220),
    transform_item(2, 366, 242),
    transform_item(3, 366, 264),
    transform_item(4, 366, 286),
    transform_item(5, 622, 198),
    transform_item(6, 622, 220),
    transform_item(7, 622, 242),
    transform_item(8, 622, 264),
    transform_item(9, 622, 286),
    // 動作ごとの欄（同じ行に重ねて置き、動作に合わせて出し分ける）
    item(ID_PASTE, Kind::Check, "一度に貼り付ける（速い。クリップボードを一時的に使う）", 366, 334, 510, 22),
    item(ID_REMAP_CAPTURE, Kind::Button, "置き換え先のキーを押して設定", 366, 332, 230, 28),
    item(ID_ARGS_LABEL, Kind::Label, "引数", 366, 333, 60, 24),
    item(ID_ARGS, Kind::Edit, "", 430, 333, 446, 24),
    // 対象アプリ
    item(406, Kind::Label, "対象アプリ", 366, 364, 64, 24),
    item(ID_SCOPE, Kind::Combo, "", 430, 364, 150, 200),
    item(ID_APPS, Kind::Edit, "", 586, 364, 186, 24),
    item(ID_PICK_APP, Kind::Button, "アプリを選ぶ...", 778, 362, 98, 28),
    // メモ
    item(409, Kind::Label, "メモ", 366, 396, 60, 24),
    item(ID_MEMO, Kind::MultiEdit, "", 430, 396, 446, 42),
    item(ID_ADD, Kind::Button, "新しい割り当てとして追加(&A)", 354, 450, 262, 28),
    // 操作ボタン
    item(ID_NOTE, Kind::Note, "", 12, 488, 644, 22),
    item(ID_SAVE, Kind::Button, "保存して閉じる(&S)", 664, 482, 134, 28),
    item(ID_CANCEL, Kind::Button, "キャンセル", 806, 482, 82, 28),
];

/// 整え方のチェック 1 つ分。
const fn transform_item(index: usize, x: i32, y: i32) -> Item {
    item(ID_TRANSFORM_FIRST + index as i32, Kind::Check, TRANSFORMS[index].2, x, y, 250, 22)
}

/// 整え方のチェックか。
fn is_transform(id: i32) -> bool {
    (ID_TRANSFORM_FIRST..ID_TRANSFORM_FIRST + TRANSFORMS.len() as i32).contains(&id)
}

/// キーの入力待ちで、何を決めているか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capture {
    /// きっかけ。
    Trigger,
    /// 「キーを別のキーに置き換える」の置き換え先。
    Remap,
}

/// 画面のスレッドが持つ状態。
struct Context {
    tx: Sender<TrayMessage>,
    /// 編集中の割り当て（保存するまで settings.json には書かない）。
    rules: Vec<HotkeyRuleSetting>,
    font: HFONT,
    /// 右側の欄に割り当てを入れている最中（そのときの通知を、書き換えとして扱わない）。
    loading: bool,
    /// 右側に誤りがあって一覧に反映していないとき、その理由。
    invalid: Option<String>,
    /// 開いたときの割り当て（変えたかどうかと、保存するときにほかの場所で変えられていないかを
    /// 確かめる）。
    loaded: Vec<HotkeyRuleSetting>,
    /// 右側に出している割り当ての位置（`None` は新しく作るときの初期値）。
    shown: Option<usize>,
    /// 右側に割り当てを出したときの、欄の中身の控え（書き換えられたかを比べる）。
    baseline: String,
    /// きっかけの欄の控えと、そのときのきっかけ（設定の書き方）。きっかけの欄がこの控えのまま
    /// なら、きっかけは欄から作らずにこれを使う（欄で表せない左右の指定や、読めない書き方を
    /// 失わないため。「キーを押して設定」で決めたきっかけもここに入れる）。
    trigger_keep: (String, String),
    /// 編集中のマクロの手順（「手順を編集...」で変える）。
    steps: Vec<MacroStepSetting>,
    /// キーの入力待ちの最中なら、何を決めているか。
    capture: Option<Capture>,
    /// 右側に出したきっかけの、修飾キーの左右の指定（欄では表せないので控えておき、きっかけの
    /// 欄を変えたときも、チェックが残っている修飾キーの分は引き継ぐ）。
    sides: ModSides,
    /// 右側に出した割り当ての除くアプリ（対象アプリと両方が書かれていたとき。画面には対象アプリ
    /// だけを出すので、控えておいて、対象アプリの範囲のまま保存するときに戻す）。
    exclude_keep: Vec<String>,
}

// ボタンに名前を付けた確認（`ui::ask_choice`）に替えたので、「はい・いいえ・キャンセル」の確認は
// 使わなくなった。`ui.rs` から消すときに、この行も消す。
const _: unsafe fn(HWND, &str) -> Option<bool> = ui::ask_yes_no_cancel;

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// 開いているキー割り当て画面。
static WINDOW: SingleWindow = SingleWindow::new();

/// 画面が開いているか（尋ねずに更新するとき、編集中に再起動しないように確かめる）。
pub fn is_open() -> bool {
    WINDOW.is_open()
}

/// キー割り当て画面を開く。すでに開いていれば手前に出す。
///
/// `rules` は現在の割り当て。値貼り付けのキーは、保存するときに settings.json から読み直す。
pub fn open(tx: Sender<TrayMessage>, rules: Vec<HotkeyRuleSetting>) {
    // マクロの操作を記録している間は、画面が隠れていて使えない。トレイから開かれたら記録を終える
    // （Pause キーの無いキーボードでも止められるように）。記録を終えると画面が戻る。
    if macro_window::stop_recording() {
        return;
    }
    WINDOW.open(move || unsafe { thread_main(tx, rules) });
}

/// 開いていれば閉じ（保存はしない）、スレッドが終わるのを待つ。アプリの終了時に呼ぶ。
pub fn close() {
    WINDOW.close();
}

unsafe fn thread_main(
    tx: Sender<TrayMessage>,
    rules: Vec<HotkeyRuleSetting>,
) {
    ui::init_common_controls();
    let title = format!("キー割り当て - アタイの貼り付け v{}", env!("CARGO_PKG_VERSION"));
    let Some(hwnd) = ui::create_top_window(w!("AtaiPasteHotkeys"), Some(wnd_proc), &title) else {
        log::error!("キー割り当て画面を作成できませんでした");
        show_message(HWND::default(), "キー割り当て画面を開けませんでした。", MB_ICONERROR);
        return;
    };
    let dpi = ui::fit_dpi(GetDpiForWindow(hwnd), CLIENT_W, CLIENT_H);
    let font = ui::create_ui_font(dpi);
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            tx,
            loaded: rules.clone(),
            shown: (!rules.is_empty()).then_some(0),
            baseline: String::new(),
            trigger_keep: (String::new(), String::new()),
            steps: Vec::new(),
            capture: None,
            sides: ModSides::ANY,
            exclude_keep: Vec::new(),
            rules,
            font,
            loading: false,
            invalid: None,
        })
    });

    ui::create_controls(hwnd, ITEMS, font);
    ui::add_combo_items(hwnd, ID_TRIGGER_KIND, TRIGGER_KINDS.iter().copied());
    ui::add_combo_items(hwnd, ID_KEY, KEYS.iter().map(|(name, _)| *name));
    ui::add_combo_items(hwnd, ID_MOUSE, MOUSE_NAMES.iter().copied());
    ui::add_combo_items(hwnd, ID_MOD_ALONE, MOD_ALONE_KEYS.iter().map(|(name, _)| *name));
    ui::add_combo_items(hwnd, ID_DOUBLE, DOUBLE_KEYS.iter().map(|(name, _)| *name));
    ui::add_combo_items(hwnd, ID_ACTION, ACTIONS.iter().map(|a| a.name));
    ui::add_combo_items(hwnd, ID_SCOPE, SCOPES.iter().copied());
    // 最初の割り当てを選んでおく（無ければ新しく作るときの初期値を出す）。
    let first = CONTEXT.with(|c| c.borrow().as_ref().and_then(|ctx| ctx.rules.first().cloned()));
    refresh_list(hwnd, first.as_ref().map(|_| 0));
    load_editor(hwnd, &first.unwrap_or_else(new_rule));
    ui::place_window(hwnd, dpi, CLIENT_W, CLIENT_H);
    ui::layout(hwnd, ITEMS, dpi);
    WINDOW.set_window(hwnd);

    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    ui::focus(hwnd, ID_LIST);

    run_message_loop(hwnd);

    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().take() {
            let _ = DeleteObject(context.font);
        }
    });
}

/// メッセージループを回す（画面が閉じるまで戻らない）。一覧での Delete と Enter は、ダイアログの
/// 扱い（Enter で「保存して閉じる」など）より先に見る。
unsafe fn run_message_loop(hwnd: HWND) {
    let list = GetDlgItem(hwnd, ID_LIST).unwrap_or_default();
    let mut msg = MSG::default();
    while IsWindow(hwnd).as_bool() && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        if msg.message == WM_KEYDOWN
            && msg.hwnd == list
            && msg.wParam.0 == usize::from(VK_DELETE.0)
            && !capturing()
        {
            on_delete(hwnd);
            continue;
        }
        if macro_window::handle_enter(hwnd, &msg) || IsDialogMessageW(hwnd, &msg).as_bool() {
            continue;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

/// 新しく作るときの初期値。
fn new_rule() -> HotkeyRuleSetting {
    HotkeyRuleSetting {
        hotkey: "Ctrl+Alt+A".into(),
        action: "send_keys".into(),
        ..Default::default()
    }
}

/// 複製した割り当ての名前（後ろに「（コピー）」を付ける。長さの上限に収める）。
fn copy_name(name: &str) -> String {
    let keep = MAX_NAME_CHARS.saturating_sub(COPY_SUFFIX.chars().count());
    let base: String = name.trim().chars().take(keep).collect();
    format!("{base}{COPY_SUFFIX}")
}

/// 一覧に出す文字。
fn list_texts() -> Vec<String> {
    CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ctx| {
                // メッセージが「割り当て 3」のように番号で呼ぶので、行の頭に番号を付ける。
                ctx.rules
                    .iter()
                    .enumerate()
                    .map(|(i, rule)| format!("{}. {}", i + 1, hotkey_rules::describe(rule)))
                    .collect()
            })
            .unwrap_or_default()
    })
}

unsafe fn refresh_list(hwnd: HWND, select: Option<usize>) {
    let texts = list_texts();
    ui::set_list_items(hwnd, ID_LIST, &texts, select);
    ui::fit_list_width(hwnd, ID_LIST, &texts);
}

/// 右側に出している割り当ての位置（新しく作っているときは `None`）。
fn shown_index() -> Option<usize> {
    CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|ctx| ctx.shown.filter(|i| *i < ctx.rules.len()))
    })
}

/// 右側が新しい割り当てか、何番目の編集かを枠の見出しに出し、使えないボタンを押せなくする。
unsafe fn update_mode(hwnd: HWND) {
    let shown = shown_index();
    let title = match shown {
        Some(i) => format!("割り当ての内容（{} 番目を編集中）", i + 1),
        None => "割り当ての内容（新規）".to_string(),
    };
    set_text(hwnd, ID_GROUP, &title);
    update_note(hwnd);
    // 一覧にある割り当ては、直すとその場で反映するので、「追加」は新しい割り当てのときだけ使う。
    ui::set_enabled(hwnd, ID_ADD, shown.is_none());
    let selected = ui::list_index(hwnd, ID_LIST).is_some();
    for id in [ID_UP, ID_DOWN, ID_DUPLICATE, ID_DELETE] {
        ui::set_enabled(hwnd, id, selected);
    }
}

/// 下の説明を書き直す。
unsafe fn update_note(hwnd: HWND) {
    let shown = shown_index();
    let (empty, invalid) = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map_or((true, None), |ctx| (ctx.rules.is_empty(), ctx.invalid.clone()))
    });
    let note = match (shown, invalid) {
        (Some(i), Some(message)) => {
            // 1 行に収めるため、はじめの 1 文だけを出す。
            let reason = message.split('。').next().unwrap_or_default();
            format!("{} 番目にまだ反映していません: {reason}", i + 1)
        }
        (Some(_), None) => {
            "直した内容は、そのまま一覧に反映されます。「保存して閉じる」で使えるようになります。".into()
        }
        (None, _) if empty => {
            "割り当てはまだありません。右側できっかけと動作を決めて「追加」を押してください。".into()
        }
        (None, _) => "右側できっかけと動作を決めて「追加」を押すと、一覧に加わります。".to_string(),
    };
    // 同じ文を書き直して、ちらつかせない。
    if get_text(hwnd, ID_NOTE) != note {
        set_text(hwnd, ID_NOTE, &note);
    }
}

/// 右側の欄に入れている最中の印を付け、前の印を返す。
fn set_loading(loading: bool) -> bool {
    CONTEXT.with(|c| {
        c.borrow_mut()
            .as_mut()
            .is_some_and(|ctx| std::mem::replace(&mut ctx.loading, loading))
    })
}

/// 右側の欄が変わったとき: 一覧にある割り当ての編集なら、誤りが無ければその場で一覧に反映する。
/// 誤りがある間は前の内容のままにして、下に理由を出す。
unsafe fn live_apply(hwnd: HWND) {
    let busy = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .is_none_or(|ctx| ctx.loading || ctx.capture.is_some())
    });
    if busy {
        return;
    }
    let mut invalid = None;
    if let Some(index) = shown_index().filter(|_| editor_differs(hwnd)) {
        match read_editor(hwnd) {
            Ok(setting) => store_rule(hwnd, index, setting),
            Err((_, message)) => invalid = Some(message),
        }
    }
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.invalid = invalid;
        }
    });
    update_note(hwnd);
}

/// 右側から読んだ割り当てを `index` 番目に入れ、一覧のその行を書き直す。
unsafe fn store_rule(hwnd: HWND, index: usize, setting: HotkeyRuleSetting) {
    let before = list_texts();
    CONTEXT.with(|c| {
        if let Some(rule) = c.borrow_mut().as_mut().and_then(|ctx| ctx.rules.get_mut(index)) {
            *rule = setting;
        }
    });
    // ここまでを反映済みとする（以後、違いがあれば反映できていない変更）。
    mark_editor_clean(hwnd);
    let after = list_texts();
    if before.get(index) != after.get(index) {
        // 別の行を選ぼうとしている途中なら、その選択を残す。
        let selected = ui::list_index(hwnd, ID_LIST);
        if selected == Some(index) {
            ui::set_list_item(hwnd, ID_LIST, index, &after[index]);
            ui::fit_list_width(hwnd, ID_LIST, &after);
        } else {
            refresh_list(hwnd, selected);
        }
    }
}

/// 割り当てを右側の欄に入れる。
unsafe fn load_editor(hwnd: HWND, rule: &HotkeyRuleSetting) {
    let was_loading = set_loading(true);
    set_checked(hwnd, ID_ENABLED, rule.enabled);
    set_text(hwnd, ID_NAME, &rule.name);
    // 複数行の欄は改行を \r\n で渡す。
    set_text(hwnd, ID_MEMO, &crlf(&rule.memo));
    let action_index = ActionKind::from_setting(&rule.action)
        .and_then(|kind| ACTIONS.iter().position(|a| a.kind == kind))
        .unwrap_or(0);
    set_combo_index(hwnd, ID_ACTION, action_index);
    set_text(hwnd, ID_VALUE, &crlf(&rule.value));
    set_text(hwnd, ID_ARGS, &rule.args);
    let transforms = if ActionKind::from_setting(&rule.action) == Some(ActionKind::PasteTransform) {
        text_transform::parse_list(&rule.value).unwrap_or_default()
    } else {
        Vec::new()
    };
    for (i, (transform, _, _)) in TRANSFORMS.iter().enumerate() {
        set_checked(hwnd, ID_TRANSFORM_FIRST + i as i32, transforms.contains(transform));
    }
    set_checked(hwnd, ID_PASTE, hotkey_rules::input_is_paste(&rule.input));
    // 対象アプリと除くアプリは、どちらか一方だけを出す（両方あれば対象アプリ）。
    let apps = remap_logic::normalize_app_list(&rule.apps);
    let exclude = remap_logic::normalize_app_list(&rule.exclude_apps);
    // 両方あるときは、除くアプリを控えておく（上書きしても消えないように）。
    let exclude_keep = if apps.is_empty() { Vec::new() } else { exclude.clone() };
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.exclude_keep = exclude_keep;
            ctx.invalid = None;
        }
    });
    let (scope, shown_apps) = if !apps.is_empty() {
        (SCOPE_ONLY, apps)
    } else if !exclude.is_empty() {
        (SCOPE_EXCEPT, exclude)
    } else {
        (SCOPE_ALL, Vec::new())
    };
    set_combo_index(hwnd, ID_SCOPE, scope);
    set_text(hwnd, ID_APPS, &remap_logic::apps_to_line(&shown_apps));
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.steps = rule.steps.clone();
        }
    });
    load_trigger(hwnd, &rule.hotkey);
    update_fields(hwnd);
    mark_editor_clean(hwnd);
    set_loading(was_loading);
}

/// 改行を、複数行の欄に渡す形（\r\n）にする。
fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// きっかけ（設定の書き方）を、きっかけの欄に入れる。読めない書き方は、欄を初期値にしたうえで、
/// 欄を変えなければそのまま保存する。
unsafe fn load_trigger(hwnd: HWND, text: &str) {
    let mut kind = KIND_KEY;
    let mut mods = Hotkey::NONE;
    let mut key = 0;
    let mut mouse = 0;
    let mut alone = 0;
    let mut double = 0;
    let mut typed = String::new();
    let mut typed_end = false;
    let mut sides = ModSides::ANY;
    match Trigger::parse(text) {
        Ok(Trigger::Key { hotkey, sides: s }) => {
            mods = hotkey;
            sides = s;
            key = KEYS.iter().position(|(_, vk)| *vk == hotkey.vk).unwrap_or(0);
        }
        Ok(Trigger::ModifierAlone { vk }) => {
            kind = KIND_MOD_ALONE;
            alone = MOD_ALONE_KEYS.iter().position(|(_, v)| *v == vk).unwrap_or(0);
        }
        Ok(Trigger::Double(k)) => {
            kind = KIND_DOUBLE;
            double = DOUBLE_KEYS.iter().position(|(_, d)| *d == k).unwrap_or(0);
        }
        Ok(Trigger::Mouse {
            button,
            hotkey,
            sides: s,
        }) => {
            kind = KIND_MOUSE;
            mods = hotkey;
            sides = s;
            mouse = MouseButtonTrigger::ALL.iter().position(|b| *b == button).unwrap_or(0);
        }
        Ok(Trigger::Typed {
            text,
            on_terminator,
        }) => {
            kind = KIND_TYPED;
            typed = text;
            typed_end = on_terminator;
        }
        Err(_) => {}
    }
    let was_loading = set_loading(true);
    set_combo_index(hwnd, ID_TRIGGER_KIND, kind);
    set_checked(hwnd, ID_CTRL, mods.ctrl);
    set_checked(hwnd, ID_SHIFT, mods.shift);
    set_checked(hwnd, ID_ALT, mods.alt);
    set_checked(hwnd, ID_WIN, mods.win);
    set_combo_index(hwnd, ID_KEY, key);
    set_combo_index(hwnd, ID_MOUSE, mouse);
    set_combo_index(hwnd, ID_MOD_ALONE, alone);
    set_combo_index(hwnd, ID_DOUBLE, double);
    set_text(hwnd, ID_TYPED, &typed);
    set_checked(hwnd, ID_TYPED_END, typed_end);
    if sides != ModSides::ANY {
        // 左右を指定したきっかけなら「左右を区別する」を入れておく（キーを押して設定し直すときも
        // 左右を区別する）。
        set_checked(hwnd, ID_SIDES, true);
    }
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.sides = sides;
        }
    });
    update_trigger_controls(hwnd);
    let snapshot = trigger_snapshot(hwnd);
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.trigger_keep = (snapshot, text.trim().to_string());
        }
    });
    set_loading(was_loading);
    update_trigger_text(hwnd);
}

/// 選んでいるきっかけの種類。
unsafe fn trigger_kind(hwnd: HWND) -> usize {
    combo_index(hwnd, ID_TRIGGER_KIND).unwrap_or(KIND_KEY).min(KIND_TYPED)
}

/// きっかけの種類に合わせて、使う欄だけを出す。
unsafe fn update_trigger_controls(hwnd: HWND) {
    let kind = trigger_kind(hwnd);
    let mods = kind == KIND_KEY || kind == KIND_MOUSE;
    for id in [ID_CTRL, ID_SHIFT, ID_ALT, ID_WIN, ID_PLUS] {
        ui::set_visible(hwnd, id, mods);
    }
    ui::set_visible(hwnd, ID_KEY, kind == KIND_KEY);
    ui::set_visible(hwnd, ID_MOUSE, kind == KIND_MOUSE);
    ui::set_visible(hwnd, ID_MOD_ALONE, kind == KIND_MOD_ALONE);
    ui::set_visible(hwnd, ID_DOUBLE, kind == KIND_DOUBLE);
    ui::set_visible(hwnd, ID_TYPED, kind == KIND_TYPED);
    ui::set_visible(hwnd, ID_TYPED_END, kind == KIND_TYPED);
    // キーを押して決められる種類だけに出す（左右の区別は、修飾キーのある種類だけ）。
    let pressable = matches!(kind, KIND_KEY | KIND_MOD_ALONE | KIND_MOUSE);
    ui::set_visible(hwnd, ID_CAPTURE, pressable);
    ui::set_visible(hwnd, ID_SIDES, pressable);
}

/// きっかけの欄の中身を、比べられる 1 つの文字にする。
unsafe fn trigger_snapshot(hwnd: HWND) -> String {
    let mut parts: Vec<String> = Vec::new();
    for id in [ID_CTRL, ID_SHIFT, ID_ALT, ID_WIN, ID_TYPED_END] {
        parts.push(u8::from(is_checked(hwnd, id)).to_string());
    }
    for id in [ID_TRIGGER_KIND, ID_KEY, ID_MOUSE, ID_MOD_ALONE, ID_DOUBLE] {
        parts.push(combo_index(hwnd, id).map_or(String::new(), |i| i.to_string()));
    }
    parts.push(get_text(hwnd, ID_TYPED));
    // 左右を指定したきっかけでは、「左右を区別する」を外したことも、きっかけの変更として扱う。
    if kept_sides() != ModSides::ANY {
        parts.push(u8::from(is_checked(hwnd, ID_SIDES)).to_string());
    }
    parts.join("\u{1f}")
}

/// 控えておいた、修飾キーの左右の指定。
fn kept_sides() -> ModSides {
    CONTEXT.with(|c| c.borrow().as_ref().map_or(ModSides::ANY, |ctx| ctx.sides))
}

/// きっかけの欄から、きっかけを作る（使ってよいかは確かめない）。
unsafe fn trigger_from_controls(hwnd: HWND) -> Trigger {
    let mods = Hotkey {
        ctrl: is_checked(hwnd, ID_CTRL),
        shift: is_checked(hwnd, ID_SHIFT),
        alt: is_checked(hwnd, ID_ALT),
        win: is_checked(hwnd, ID_WIN),
        vk: 0,
    };
    // 左右の指定は、「左右を区別する」が入っていれば、チェックが残っている修飾キーの分だけ引き継ぐ。
    let sides = if is_checked(hwnd, ID_SIDES) {
        kept_sides().restricted_to(&mods)
    } else {
        ModSides::ANY
    };
    let pick = |id: i32, len: usize| combo_index(hwnd, id).unwrap_or(0).min(len - 1);
    match trigger_kind(hwnd) {
        KIND_MOD_ALONE => Trigger::ModifierAlone {
            vk: MOD_ALONE_KEYS[pick(ID_MOD_ALONE, MOD_ALONE_KEYS.len())].1,
        },
        KIND_DOUBLE => Trigger::Double(DOUBLE_KEYS[pick(ID_DOUBLE, DOUBLE_KEYS.len())].1),
        KIND_MOUSE => Trigger::Mouse {
            button: MouseButtonTrigger::ALL[pick(ID_MOUSE, MouseButtonTrigger::ALL.len())],
            hotkey: mods,
            sides,
        },
        KIND_TYPED => Trigger::Typed {
            text: get_text(hwnd, ID_TYPED).trim().to_string(),
            on_terminator: is_checked(hwnd, ID_TYPED_END),
        },
        _ => Trigger::Key {
            hotkey: Hotkey {
                vk: KEYS[pick(ID_KEY, KEYS.len())].1,
                ..mods
            },
            sides,
        },
    }
}

/// 今のきっかけ（設定の書き方）。きっかけの欄を変えていなければ、控えておいたものを使う。
unsafe fn current_trigger(hwnd: HWND) -> String {
    let keep = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.trigger_keep.clone()));
    match keep {
        Some((snapshot, text)) if snapshot == trigger_snapshot(hwnd) => text,
        _ => trigger_from_controls(hwnd).format(),
    }
}

/// 選んでいる対象アプリの範囲で、（対象アプリ, 除くアプリ）を読む（検証はしない）。
unsafe fn read_scope(hwnd: HWND) -> (Vec<String>, Vec<String>) {
    let apps = || remap_logic::normalize_apps([get_text(hwnd, ID_APPS).as_str()]);
    match combo_index(hwnd, ID_SCOPE) {
        Some(SCOPE_ONLY) => {
            // 対象アプリと除くアプリの両方が書かれていた割り当てなら、除くアプリも戻す。
            let exclude = CONTEXT
                .with(|c| c.borrow().as_ref().map(|ctx| ctx.exclude_keep.clone()))
                .unwrap_or_default();
            (apps(), exclude)
        }
        Some(SCOPE_EXCEPT) => (Vec::new(), apps()),
        _ => (Vec::new(), Vec::new()),
    }
}

/// 右側のきっかけと対象アプリが、ほかの有効な割り当てと重なるなら、その位置（0 から）。
/// 止めてある割り当ては使われないので、保存するときと同じく調べない。
unsafe fn editor_conflict(hwnd: HWND) -> Option<usize> {
    if !is_checked(hwnd, ID_ENABLED) {
        return None;
    }
    let (apps, exclude_apps) = read_scope(hwnd);
    // 重なりを調べるのは、きっかけとアプリの範囲だけ。動作の内容で検証に失敗しないよう、
    // 内容の要らない動作に置き換えて調べる（置き換えは、きっかけに使えるキーが違うのでそのまま）。
    let remap = current_info(hwnd).kind == ActionKind::RemapKey;
    let probe = HotkeyRuleSetting {
        hotkey: current_trigger(hwnd),
        action: if remap { "remap_key" } else { "paste_plain" }.into(),
        value: if remap { "F24" } else { "" }.into(),
        apps,
        exclude_apps,
        ..Default::default()
    };
    let (rules, index) = CONTEXT.with(|c| {
        let c = c.borrow();
        let ctx = c.as_ref()?;
        let mut rules = ctx.rules.clone();
        let index = match ctx.shown.filter(|i| *i < rules.len()) {
            Some(i) => {
                rules[i] = probe;
                i
            }
            None => {
                rules.push(probe);
                rules.len() - 1
            }
        };
        Some((rules, index))
    })?;
    hotkey_rules::find_trigger_conflict(&rules, index)
}

/// 「きっかけ: ...」の行を書き直す（ほかの割り当てと重なっていれば、それも出す）。
unsafe fn update_trigger_text(hwnd: HWND) {
    let text = current_trigger(hwnd);
    let shown = Trigger::parse(&text).map_or(text.clone(), |t| t.describe());
    // 重なりは目に付くように、行の先頭に出す（長いきっかけでも切れない）。
    let line = match editor_conflict(hwnd) {
        Some(other) => format!("注意: 割り当て {} と重なっています（きっかけ: {shown}）", other + 1),
        None => format!("きっかけ: {shown}"),
    };
    set_text(hwnd, ID_TRIGGER_TEXT, &line);
}

/// 右側の欄の中身を、比べられる 1 つの文字にする（検証はしない）。
unsafe fn editor_snapshot(hwnd: HWND) -> String {
    let mut parts: Vec<String> = Vec::new();
    for id in [ID_ENABLED, ID_PASTE] {
        parts.push(u8::from(is_checked(hwnd, id)).to_string());
    }
    for i in 0..TRANSFORMS.len() {
        parts.push(u8::from(is_checked(hwnd, ID_TRANSFORM_FIRST + i as i32)).to_string());
    }
    for id in [ID_ACTION, ID_SCOPE] {
        parts.push(combo_index(hwnd, id).map_or(String::new(), |i| i.to_string()));
    }
    for id in [ID_VALUE, ID_ARGS, ID_APPS, ID_NAME, ID_MEMO] {
        parts.push(get_text(hwnd, id));
    }
    // きっかけは、欄ではなく実際に保存する書き方で比べる（「キーを押して設定」で左右だけを
    // 変えたときも、変更として扱うため）。
    parts.push(current_trigger(hwnd));
    let steps = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| format!("{:?}", ctx.steps)));
    parts.push(steps.unwrap_or_default());
    parts.join("\u{1f}")
}

/// 今の右側の欄の中身を「書き換えていない状態」として覚える。
unsafe fn mark_editor_clean(hwnd: HWND) {
    let snapshot = editor_snapshot(hwnd);
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.baseline = snapshot;
        }
    });
}

/// 選んでいる動作。
unsafe fn current_info(hwnd: HWND) -> &'static hotkey_rules::ActionInfo {
    &ACTIONS[combo_index(hwnd, ID_ACTION).unwrap_or(0).min(ACTIONS.len() - 1)]
}

/// 動作に合わせて、内容の欄の見出し・説明と、使える欄を切り替える。
unsafe fn update_fields(hwnd: HWND) {
    let info = current_info(hwnd);
    let label = if info.uses_steps {
        "マクロの手順（上から順に実行します）"
    } else {
        info.value_label.unwrap_or("（この動作に設定する内容はありません）")
    };
    set_text(hwnd, ID_VALUE_LABEL, label);
    set_text(hwnd, ID_HINT, info.hint);
    // 「文字を整えて貼り付け」では、内容の欄と説明の代わりに整え方のチェックを出す。
    // 「マクロ」では、内容の欄の代わりに手順のまとめと「手順を編集...」を出す。
    ui::set_visible(hwnd, ID_VALUE, !info.uses_transforms && !info.uses_steps);
    ui::set_visible(hwnd, ID_HINT, !info.uses_transforms);
    for i in 0..TRANSFORMS.len() {
        ui::set_visible(hwnd, ID_TRANSFORM_FIRST + i as i32, info.uses_transforms);
    }
    ui::set_visible(hwnd, ID_STEPS_TEXT, info.uses_steps);
    ui::set_visible(hwnd, ID_EDIT_STEPS, info.uses_steps);
    // 動作ごとの欄は同じ行に重ねてあるので、使うものだけを出す。
    ui::set_visible(hwnd, ID_PASTE, info.kind == ActionKind::TypeText);
    ui::set_visible(hwnd, ID_REMAP_CAPTURE, info.kind == ActionKind::RemapKey);
    ui::set_visible(hwnd, ID_ARGS_LABEL, info.uses_args);
    ui::set_visible(hwnd, ID_ARGS, info.uses_args);
    ui::set_enabled(hwnd, ID_VALUE, info.value_label.is_some());
    let some_apps = matches!(combo_index(hwnd, ID_SCOPE), Some(SCOPE_ONLY | SCOPE_EXCEPT));
    ui::set_enabled(hwnd, ID_APPS, some_apps);
    ui::set_enabled(hwnd, ID_PICK_APP, some_apps);
    update_steps_text(hwnd);
    update_trigger_text(hwnd);
    update_mode(hwnd);
}

/// マクロの手順のまとめを書き直す。
unsafe fn update_steps_text(hwnd: HWND) {
    let text = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| macros::steps_summary(&ctx.steps)));
    set_text(hwnd, ID_STEPS_TEXT, &text.unwrap_or_default());
}

/// きっかけの誤りのときに移る欄。
unsafe fn trigger_focus_id(hwnd: HWND) -> i32 {
    match trigger_kind(hwnd) {
        KIND_MOD_ALONE => ID_MOD_ALONE,
        KIND_DOUBLE => ID_DOUBLE,
        KIND_MOUSE => ID_MOUSE,
        KIND_TYPED => ID_TYPED,
        _ => ID_KEY,
    }
}

/// 右側の欄を読み、検証する。誤りがあれば、直すべき欄の ID と理由を返す。
unsafe fn read_editor(hwnd: HWND) -> Result<HotkeyRuleSetting, (i32, String)> {
    let info = current_info(hwnd);
    let (apps, exclude_apps) = read_scope(hwnd);
    match combo_index(hwnd, ID_SCOPE) {
        Some(SCOPE_ONLY) if apps.is_empty() => {
            return Err((
                ID_APPS,
                "対象アプリを 1 つ以上入力してください（例: EXCEL.EXE）。すべてのアプリで使うときは「すべてのアプリ」を選びます。".into(),
            ));
        }
        Some(SCOPE_EXCEPT) if exclude_apps.is_empty() => {
            return Err((
                ID_APPS,
                "除くアプリを 1 つ以上入力してください（例: EXCEL.EXE）。すべてのアプリで使うときは「すべてのアプリ」を選びます。".into(),
            ));
        }
        _ => {}
    }
    let steps = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.steps.clone()));
    let setting = HotkeyRuleSetting {
        enabled: is_checked(hwnd, ID_ENABLED),
        hotkey: current_trigger(hwnd),
        action: info.key.to_string(),
        // 改行は \n にそろえて保存する。内容を使わない動作では空にする。
        value: if info.uses_transforms {
            let checked: Vec<_> = TRANSFORMS
                .iter()
                .enumerate()
                .filter(|(i, _)| is_checked(hwnd, ID_TRANSFORM_FIRST + *i as i32))
                .map(|(_, (transform, _, _))| *transform)
                .collect();
            text_transform::format_list(&checked)
        } else if info.value_label.is_some() {
            get_text(hwnd, ID_VALUE).replace("\r\n", "\n")
        } else {
            String::new()
        },
        args: if info.uses_args {
            get_text(hwnd, ID_ARGS).trim().to_string()
        } else {
            String::new()
        },
        apps,
        // 「文字を入力する」のときだけ意味がある。ほかの動作では既定のまま。
        input: if info.kind == ActionKind::TypeText && !is_checked(hwnd, ID_PASTE) {
            "keys".to_string()
        } else {
            "paste".to_string()
        },
        name: get_text(hwnd, ID_NAME).trim().to_string(),
        memo: get_text(hwnd, ID_MEMO).replace("\r\n", "\n").trim_end().to_string(),
        exclude_apps,
        // 手順は「マクロ」のときだけ保存する。
        steps: if info.uses_steps {
            steps.unwrap_or_default()
        } else {
            Vec::new()
        },
    };
    if let Err(e) = Rule::from_setting(&setting) {
        let id = match e.field {
            Field::Hotkey => trigger_focus_id(hwnd),
            Field::Action => ID_ACTION,
            Field::Steps => ID_EDIT_STEPS,
            Field::Name => ID_NAME,
            Field::Value if info.uses_transforms => ID_TRANSFORM_FIRST,
            Field::Value => ID_VALUE,
        };
        return Err((id, format!("{}。", e.message.trim_end_matches('。'))));
    }
    Ok(setting)
}

/// 「選ぶ...」: 開いているアプリの一覧からプロセス名を選び、対象アプリの欄に足す。
unsafe fn on_pick_app(hwnd: HWND) {
    let Some(name) = process_picker::choose(hwnd) else {
        return;
    };
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let apps = remap_logic::add_app(&get_text(hwnd, ID_APPS), &name);
    set_text(hwnd, ID_APPS, &remap_logic::apps_to_line(&apps));
    ui::focus(hwnd, ID_APPS);
}

/// 「手順を編集...」: マクロの手順の編集画面を開き、「OK」なら手順を置き換える。
unsafe fn on_edit_steps(hwnd: HWND) {
    let steps = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.steps.clone()));
    let Some(edited) = macro_window::edit(hwnd, steps.unwrap_or_default()) else {
        return;
    };
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.steps = edited;
        }
    });
    update_steps_text(hwnd);
    live_apply(hwnd);
    ui::focus(hwnd, ID_EDIT_STEPS);
}

// --- キーを押して決める ---

/// キーの入力待ちの最中か。
fn capturing() -> bool {
    CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|ctx| ctx.capture.is_some()))
}

/// 「キーを押して設定」「置き換え先のキーを押して設定」: キーの入力待ちを始める。
unsafe fn start_capture(hwnd: HWND, target: Capture) {
    if capturing() {
        cancel_capture(hwnd);
        return;
    }
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.capture = Some(target);
        }
    });
    let distinguish = target == Capture::Trigger && is_checked(hwnd, ID_SIDES);
    keyboard::capture_start(hwnd.0 as isize, WM_APP_CAPTURED, distinguish);
    if !keyboard::is_capturing() {
        CONTEXT.with(|c| {
            if let Some(ctx) = c.borrow_mut().as_mut() {
                ctx.capture = None;
            }
        });
        show_message(hwnd, "キーの入力待ちを始められませんでした。", MB_ICONWARNING);
        return;
    }
    set_capture_ui(hwnd, Some(target));
}

/// キーの入力待ちを取りやめる（待っていなければ何もしない）。
unsafe fn cancel_capture(hwnd: HWND) {
    let was = CONTEXT.with(|c| c.borrow_mut().as_mut().and_then(|ctx| ctx.capture.take()));
    if was.is_some() {
        keyboard::capture_cancel();
        set_capture_ui(hwnd, None);
    }
}

/// 入力待ちの間は、押しているボタン（取りやめに使う）のほかを使えなくする。
unsafe fn set_capture_ui(hwnd: HWND, target: Option<Capture>) {
    let button = if target == Some(Capture::Remap) {
        ID_REMAP_CAPTURE
    } else {
        ID_CAPTURE
    };
    for item in ITEMS {
        ui::set_enabled(hwnd, item.id, target.is_none() || item.id == button);
    }
    if target.is_some() {
        set_text(hwnd, button, "入力待ち...（Esc で取りやめ）");
        ui::focus(hwnd, button);
    } else {
        set_text(hwnd, ID_CAPTURE, "キーを押して設定");
        set_text(hwnd, ID_REMAP_CAPTURE, "置き換え先のキーを押して設定");
        // 動作や対象アプリによって使えない欄を、灰色に戻す。
        update_fields(hwnd);
    }
}

/// キーの入力待ちが終わった（`WM_APP_CAPTURED`）。押されたキーを欄に入れる。
unsafe fn on_captured(hwnd: HWND, available: bool) {
    let target = CONTEXT.with(|c| c.borrow_mut().as_mut().and_then(|ctx| ctx.capture.take()));
    // 取り出しておかないと、次の入力待ちで古いものが残る。
    let text = keyboard::capture_take();
    let Some(target) = target else {
        return;
    };
    set_capture_ui(hwnd, None);
    let button = if target == Capture::Remap {
        ID_REMAP_CAPTURE
    } else {
        ID_CAPTURE
    };
    ui::focus(hwnd, button);
    let Some(text) = text.filter(|_| available) else {
        return;
    };
    match target {
        Capture::Trigger => {
            // 押したきっかけ（左右の指定を含む）を、そのまま保存するきっかけにする。
            load_trigger(hwnd, &text);
            live_apply(hwnd);
            ui::focus(hwnd, ID_CAPTURE);
        }
        Capture::Remap => {
            let key = match Trigger::parse(&text) {
                Ok(Trigger::Key { hotkey, .. }) => hotkey.format(),
                Ok(Trigger::ModifierAlone { vk }) => {
                    remap_logic::modifier_name(vk).unwrap_or_default().to_string()
                }
                _ => {
                    show_message(
                        hwnd,
                        "置き換え先には、キーボードのキーを押してください。",
                        MB_ICONWARNING,
                    );
                    return;
                }
            };
            // 複数行の欄は、書き込んでも変わった通知が来ない。
            set_text(hwnd, ID_VALUE, &key);
            live_apply(hwnd);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if capturing() {
                // 入力待ちの間は、取りやめ（押したボタンをもう一度・キャンセル）だけを受け付ける。
                if code == BN_CLICKED && matches!(id, ID_CAPTURE | ID_REMAP_CAPTURE | ID_CANCEL) {
                    cancel_capture(hwnd);
                }
                return LRESULT(0);
            }
            match (id, code) {
                (ID_LIST, LBN_SELCHANGE) => on_select(hwnd),
                (ID_ACTION | ID_SCOPE, CBN_SELCHANGE | CBN_CLOSEUP) => {
                    update_fields(hwnd);
                    live_apply(hwnd);
                }
                (ID_TRIGGER_KIND, CBN_SELCHANGE | CBN_CLOSEUP) => {
                    update_trigger_controls(hwnd);
                    update_trigger_text(hwnd);
                    live_apply(hwnd);
                }
                (ID_KEY | ID_MOUSE | ID_MOD_ALONE | ID_DOUBLE, CBN_SELCHANGE | CBN_CLOSEUP)
                | (
                    ID_CTRL | ID_SHIFT | ID_ALT | ID_WIN | ID_SIDES | ID_TYPED_END | ID_ENABLED,
                    BN_CLICKED,
                )
                | (ID_TYPED | ID_APPS, EN_CHANGE) => {
                    update_trigger_text(hwnd);
                    live_apply(hwnd);
                }
                (ID_NAME | ID_MEMO | ID_VALUE | ID_ARGS, EN_CHANGE) | (ID_PASTE, BN_CLICKED) => {
                    live_apply(hwnd)
                }
                (id, BN_CLICKED) if is_transform(id) => live_apply(hwnd),
                (ID_CAPTURE, BN_CLICKED) => start_capture(hwnd, Capture::Trigger),
                (ID_REMAP_CAPTURE, BN_CLICKED) => start_capture(hwnd, Capture::Remap),
                (ID_EDIT_STEPS, BN_CLICKED) => on_edit_steps(hwnd),
                (ID_ADD, BN_CLICKED) => {
                    on_add(hwnd);
                }
                (ID_DELETE, BN_CLICKED) => on_delete(hwnd),
                (ID_DUPLICATE, BN_CLICKED) => on_duplicate(hwnd),
                (ID_NEW, BN_CLICKED) => on_new(hwnd),
                (ID_UP, BN_CLICKED) => on_move(hwnd, -1),
                (ID_DOWN, BN_CLICKED) => on_move(hwnd, 1),
                (ID_EXPORT, BN_CLICKED) => on_export(hwnd),
                (ID_IMPORT, BN_CLICKED) => on_import(hwnd),
                (ID_PICK_APP, BN_CLICKED) => on_pick_app(hwnd),
                // 入力欄や一覧で Enter を押しただけでは届かない（macro_window::handle_enter）。
                (ID_SAVE, BN_CLICKED) => on_save(hwnd),
                (ID_CANCEL, BN_CLICKED) => on_close(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_CAPTURED => {
            on_captured(hwnd, wparam.0 != 0);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            // 反映できない理由は赤い文字で出す。
            let note = GetDlgItem(hwnd, ID_NOTE).unwrap_or_default();
            let invalid = CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|ctx| ctx.invalid.is_some()));
            if invalid && !note.is_invalid() && lparam.0 == note.0 as isize {
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetTextColor(hdc, COLORREF(0x0000_00C0));
                SetBkMode(hdc, TRANSPARENT);
                return LRESULT(GetSysColorBrush(COLOR_BTNFACE).0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            cancel_capture(hwnd);
            on_close(hwnd);
            LRESULT(0)
        }
        ui::WM_APP_FORCE_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let old = CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.font));
            let font = macro_window::on_dpi_changed_fitted(
                hwnd,
                ITEMS,
                wparam,
                lparam,
                old.unwrap_or_default(),
                (CLIENT_W, CLIENT_H),
            );
            CONTEXT.with(|c| {
                if let Some(context) = c.borrow_mut().as_mut() {
                    context.font = font;
                }
            });
            // 文字の大きさが変わるので、一覧の横スクロールの幅を測り直す。
            ui::fit_list_width(hwnd, ID_LIST, &list_texts());
            LRESULT(0)
        }
        WM_DESTROY => {
            // 入力待ちのまま閉じられたとき（アプリの終了など）は、取りやめておく。
            let was = CONTEXT.with(|c| c.borrow_mut().as_mut().and_then(|ctx| ctx.capture.take()));
            if was.is_some() {
                keyboard::capture_cancel();
            }
            WINDOW.set_window(HWND::default());
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 別の操作に移る（`saving` なら保存する）前に、右側の、一覧に入っていない内容を片付ける。
/// まだ追加していない新しい割り当ては追加するか捨てるかを、反映できない変更（入力の誤り）は
/// 直すか捨てるかを尋ねる。進んでよければ `true`。追加したときは、一覧でその割り当てを選ぶ。
unsafe fn settle_editor(hwnd: HWND, saving: bool) -> bool {
    if !editor_differs(hwnd) {
        return true;
    }
    let rule = match shown_index() {
        None => {
            let question = format!(
                "右側に書いた新しい割り当ては、まだ一覧に追加されていません。\n\
                 追加してから{}ますか？",
                if saving { "保存し" } else { "進み" }
            );
            let answer = ui::ask_choice(hwnd, &question, &["追加する", "捨てる", "戻る"], 0);
            if !IsWindow(hwnd).as_bool() {
                return false;
            }
            match answer {
                Some(0) => return on_add(hwnd),
                Some(1) => new_rule(),
                _ => return false,
            }
        }
        Some(index) => match read_editor(hwnd) {
            Ok(setting) => {
                store_rule(hwnd, index, setting);
                return true;
            }
            Err((id, message)) => {
                let question = format!(
                    "{message}\n\nこのままでは、直した内容を {} 番目の割り当てに反映できません。",
                    index + 1
                );
                let discard = if saving {
                    "変更を捨てて保存する"
                } else {
                    "変更を捨てて進む"
                };
                let answer = ui::ask_choice(hwnd, &question, &["戻って直す", discard], 0);
                if !IsWindow(hwnd).as_bool() {
                    return false;
                }
                if answer != Some(1) {
                    ui::focus(hwnd, id);
                    return false;
                }
                let rule = CONTEXT.with(|c| c.borrow().as_ref().and_then(|ctx| ctx.rules.get(index).cloned()));
                rule.unwrap_or_default()
            }
        },
    };
    // 捨てた内容が右側に残って、あとでまた尋ねることのないように入れ直す。
    load_editor(hwnd, &rule);
    true
}

/// 一覧で選んだ割り当てを右側に出す。
unsafe fn on_select(hwnd: HWND) {
    cancel_capture(hwnd);
    let shown = CONTEXT.with(|c| c.borrow().as_ref().and_then(|ctx| ctx.shown));
    let target = ui::list_index(hwnd, ID_LIST);
    if target == shown {
        return;
    }
    if !settle_editor(hwnd, false) {
        // 選び直す前の行に戻す（右側の変更を残す）。
        if IsWindow(hwnd).as_bool() {
            refresh_list(hwnd, shown);
            update_mode(hwnd);
        }
        return;
    }
    // 新しい割り当てを追加すると、それが選ばれる（最後に足すので、選んだ行の位置は変わらない）。
    if ui::list_index(hwnd, ID_LIST) != target {
        refresh_list(hwnd, target);
    }
    show_selected(hwnd);
}

/// 「新規」: 一覧の選択を外し、右側を新しい割り当ての初期値にする。
unsafe fn on_new(hwnd: HWND) {
    if !settle_editor(hwnd, false) {
        return;
    }
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.shown = None;
        }
    });
    refresh_list(hwnd, None);
    load_editor(hwnd, &new_rule());
    ui::focus(hwnd, ID_TRIGGER_KIND);
}

/// 「複製」: 一覧で選んでいる割り当てを複製して、すぐ下に入れる。
unsafe fn on_duplicate(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    if !settle_editor(hwnd, false) {
        return;
    }
    let copied = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        let mut rule = ctx.rules.get(index)?.clone();
        rule.name = copy_name(&rule.name);
        ctx.rules.insert(index + 1, rule);
        ctx.shown = Some(index + 1);
        Some(index + 1)
    });
    if let Some(copied) = copied {
        refresh_list(hwnd, Some(copied));
        show_selected(hwnd);
    }
}

/// 右側が、出したとき（新しく作るときは初期値）から書き換えられているか。
unsafe fn editor_differs(hwnd: HWND) -> bool {
    let baseline = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.baseline.clone()));
    baseline.is_some_and(|baseline| baseline != editor_snapshot(hwnd))
}

/// 一覧で選んでいる割り当てを右側に出す（確かめずに）。
unsafe fn show_selected(hwnd: HWND) {
    let index = ui::list_index(hwnd, ID_LIST);
    let rule = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        ctx.shown = index;
        index.and_then(|i| ctx.rules.get(i).cloned())
    });
    if let Some(rule) = rule {
        load_editor(hwnd, &rule);
    }
}

/// 右側の内容を、新しい割り当てとして一覧の最後に足す。足したら `true`。ほかの割り当てとの
/// 重なりは、直しているときと同じく「きっかけ」の行に出し、保存するときにまとめて確かめる。
unsafe fn on_add(hwnd: HWND) -> bool {
    let setting = match read_editor(hwnd) {
        Ok(setting) => setting,
        Err((id, message)) => {
            ui::report_invalid(hwnd, id, &message);
            return false;
        }
    };
    let index = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        ctx.rules.push(setting);
        ctx.shown = Some(ctx.rules.len() - 1);
        ctx.shown
    });
    refresh_list(hwnd, index);
    mark_editor_clean(hwnd);
    update_trigger_text(hwnd);
    update_mode(hwnd);
    // 押せなくなった「追加」にフォーカスが残らないように。
    ui::focus(hwnd, ID_LIST);
    true
}

/// 一覧で選んでいる割り当てを消す。
unsafe fn on_delete(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let Some(target) = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|ctx| ctx.rules.get(index).map(hotkey_rules::describe))
    }) else {
        return;
    };
    let question = format!("{} 番目の割り当てを削除しますか？\n\n{target}", index + 1);
    if !ui::ask_danger(hwnd, &question) || !IsWindow(hwnd).as_bool() {
        return;
    }
    let next = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        if index >= ctx.rules.len() {
            return None;
        }
        ctx.rules.remove(index);
        // 消したあとは、同じ位置（最後なら 1 つ上）を選ぶ。
        (!ctx.rules.is_empty()).then(|| index.min(ctx.rules.len() - 1))
    });
    refresh_list(hwnd, next);
    if next.is_some() {
        show_selected(hwnd);
    } else {
        CONTEXT.with(|c| {
            if let Some(ctx) = c.borrow_mut().as_mut() {
                ctx.shown = None;
                ctx.invalid = None;
            }
        });
        // 押せなくなったボタンにフォーカスが残らないように。
        ui::focus(hwnd, ID_LIST);
        mark_editor_clean(hwnd);
        update_trigger_text(hwnd);
        update_mode(hwnd);
    }
}

/// 一覧で選んでいる割り当てを上下に動かす（上にあるものが先に調べられる）。
unsafe fn on_move(hwnd: HWND, delta: isize) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let moved = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        let to = index.checked_add_signed(delta).filter(|to| *to < ctx.rules.len())?;
        ctx.rules.swap(index, to);
        // 右側に出している割り当ての位置も入れ替える。
        ctx.shown = ctx.shown.map(|s| {
            if s == index {
                to
            } else if s == to {
                index
            } else {
                s
            }
        });
        Some(to)
    });
    if let Some(to) = moved {
        refresh_list(hwnd, Some(to));
        update_trigger_text(hwnd);
        update_mode(hwnd);
    }
}

/// 「保存して閉じる」: きっかけの重なりを確かめて settings.json に書き、メインスレッドへ反映を頼んで閉じる。
unsafe fn on_save(hwnd: HWND) {
    if !settle_editor(hwnd, true) {
        return;
    }
    // 確かめている間に、アプリの終了で画面が閉じられていたら、保存しない。
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let Some((tx, rules, loaded)) = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ctx| (ctx.tx.clone(), ctx.rules.clone(), ctx.loaded.clone()))
    }) else {
        return;
    };
    let saved = config::Settings::load();
    // 開いている間に、ほかの場所（設定の読み込みなど）でキー割り当てが変えられていないか。
    if saved.hotkeys != loaded
        && (!ui::ask_danger(
            hwnd,
            "この画面を開いたあとで、キー割り当てがほかの場所で変えられています\n\
             （設定の読み込みなど）。この画面の内容で上書きしますか？",
        ) || !IsWindow(hwnd).as_bool())
    {
        return;
    }
    // 値貼り付けのキーは、開いたあとで設定画面で変えられていることがあるので読み直す。
    // 値貼り付けが先に効くので、同じキーの割り当ては使われない（保存しない）。
    let remap = (
        Hotkey::from_setting(&saved.remap.hotkey).0,
        remap_logic::effective_target_apps(&saved.remap.target_apps),
    );
    for (i, rule) in rules.iter().enumerate() {
        if hotkey_rules::find_conflict(std::slice::from_ref(rule), (remap.0, &remap.1)).is_some() {
            show_message(
                hwnd,
                &format!(
                    "{} 番目の割り当て（{}）は、値貼り付けのキーと同じです。値貼り付けが先に効くため、\
                     この割り当ては使われません。別のキーにするか、設定画面で値貼り付けのキーを変えてください。",
                    i + 1,
                    hotkey_rules::describe(rule)
                ),
                MB_ICONWARNING,
            );
            return;
        }
    }
    // クリップボードの履歴を出すキー（設定画面で決める）と重なっていないか。
    let history = clip_history::Config::from_settings(&saved.clipboard_history);
    if let Some(key) = history.hotkey.filter(|_| history.enabled) {
        if let Some(n) = hotkey_rules::find_key_in_rules(&rules, key) {
            show_message(
                hwnd,
                &format!(
                    "{n} 番目の割り当て（{}）は、クリップボードの履歴を出すキーと同じです。\
                     履歴の一覧が先に出るため、この割り当ては使われません。別のキーにするか、\
                     設定画面でクリップボードの履歴を出すキーを変えてください。",
                    key.format()
                ),
                MB_ICONWARNING,
            );
            return;
        }
    }
    // クリップボードの履歴を 2 回押しで出すときは、同じ 2 回押しの割り当ては使われない。
    if let Some(key) = history.trigger.double_tap_key().filter(|_| history.enabled) {
        if let Some(n) = hotkey_rules::find_double_in_rules(&rules, key) {
            show_message(
                hwnd,
                &format!(
                    "{n} 番目の割り当て（{}）は、クリップボードの履歴を出す 2 回押しと同じです。\
                     履歴の一覧が先に出るため、この割り当ては使われません。別のきっかけにするか、\
                     設定画面でクリップボードの履歴の出し方を変えてください。",
                    Trigger::Double(key).format()
                ),
                MB_ICONWARNING,
            );
            return;
        }
    }
    // 割り当てどうしの重なりは、対象アプリを分けて使う人もいるので、止めずに確かめる。
    if let Some((first, second)) = hotkey_rules::first_overlap(&rules) {
        let question = format!(
            "割り当て {}（{}）と割り当て {}（{}）が、同じきっかけで同じアプリに効きます。\n\
             一覧で上にある {} 番目だけが使われます。",
            first + 1,
            hotkey_rules::describe(&rules[first]),
            second + 1,
            hotkey_rules::describe(&rules[second]),
            first + 1
        );
        let answer = ui::ask_choice(hwnd, &question, &["戻って直す", "このまま保存する"], 0);
        if answer != Some(1) || !IsWindow(hwnd).as_bool() {
            return;
        }
    }
    if let Err(e) = config::save_hotkeys(&rules) {
        log::error!("キー割り当ての保存に失敗: {e}");
        show_message(hwnd, &format!("キー割り当てを保存できませんでした。\n\n{e}"), MB_ICONERROR);
        return;
    }
    log::info!("キー割り当てを保存しました（{} 件）", rules.len());
    let _ = tx.send(TrayMessage::HotkeysSaved(rules));
    let _ = DestroyWindow(hwnd);
}

/// 書き出し・読み込みで選べるファイルの種類。
const FILE_FILTER: &str = "キー割り当て (*.json)\0*.json\0すべてのファイル (*.*)\0*.*\0";

/// 「書き出す...」: 一覧にある割り当て（保存前のものも含む）をファイルに書き出す。
unsafe fn on_export(hwnd: HWND) {
    // 編集中の変更も書き出す。
    if !settle_editor(hwnd, false) {
        return;
    }
    let rules = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.rules.clone()));
    let Some(rules) = rules.filter(|r| !r.is_empty()) else {
        show_message(hwnd, "書き出す割り当てがありません。", MB_ICONWARNING);
        return;
    };
    let Some(path) = ui::choose_file(hwnd, true, FILE_FILTER, "json", "キー割り当て.json") else {
        return;
    };
    let result = config::hotkeys_to_json(&rules)
        .and_then(|text| std::fs::write(&path, text).map_err(|e| e.to_string()));
    match result {
        Ok(()) => {
            log::info!("キー割り当てを書き出しました（{} 件、{}）", rules.len(), path.display());
            show_message(
                hwnd,
                &format!("{} 件の割り当てを書き出しました。\n\n{}", rules.len(), path.display()),
                MB_ICONINFORMATION,
            );
        }
        Err(e) => show_message(
            hwnd,
            &format!("書き出せませんでした。\n\n{}\n{e}", path.display()),
            MB_ICONERROR,
        ),
    }
}

/// 「読み込む...」: 書き出したファイル（または settings.json）から割り当てを読み、今の一覧の
/// 後ろに足すか、今の一覧と置き換える。「保存して閉じる」を押すまでは使わない。
unsafe fn on_import(hwnd: HWND) {
    // 読み込むと右側に読み込んだ割り当てを出すので、先に右側の変更を片付ける。
    if !settle_editor(hwnd, false) {
        return;
    }
    let Some(path) = ui::choose_file(hwnd, false, FILE_FILTER, "json", "") else {
        return;
    };
    let read = std::fs::metadata(&path)
        .map_err(|e| e.to_string())
        .and_then(|m| {
            if m.len() > config::HOTKEYS_FILE_MAX_BYTES {
                Err("ファイルが大きすぎます".to_string())
            } else {
                std::fs::read_to_string(&path).map_err(|e| e.to_string())
            }
        })
        .and_then(|text| config::hotkeys_from_json(&text));
    let imported = match read {
        Ok(imported) if !imported.is_empty() => imported,
        Ok(_) => {
            show_message(hwnd, "このファイルには割り当てがありません。", MB_ICONWARNING);
            return;
        }
        Err(e) => {
            show_message(
                hwnd,
                &format!("読み込めませんでした。\n\n{}\n{e}", path.display()),
                MB_ICONERROR,
            );
            return;
        }
    };
    let current = CONTEXT.with(|c| c.borrow().as_ref().map_or(0, |ctx| ctx.rules.len()));
    let append = if current == 0 {
        true
    } else {
        let text = format!(
            "{} 件の割り当てを読み込みます。\n\n\
             後ろに足す: 今の {current} 件は残します。\n\
             置き換える: 今の {current} 件を消します。",
            imported.len()
        );
        match ui::ask_choice(hwnd, &text, &["後ろに足す", "置き換える", "キャンセル"], 0) {
            Some(0) => true,
            Some(1) => false,
            _ => return,
        }
    };
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let count = imported.len();
    // 使えない割り当て（マクロの手順の誤りなども含む）を数え、はじめのいくつかは理由も出す。
    let problems: Vec<String> = imported
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Rule::from_setting(r).err().map(|e| (i, e)))
        .map(|(i, e)| format!("・{} 件目: {}", i + 1, e.message.trim_end_matches('。')))
        .collect();
    let first = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        if !append {
            ctx.rules.clear();
        }
        let first = ctx.rules.len();
        ctx.rules.extend(imported);
        Some(first)
    });
    refresh_list(hwnd, first);
    show_selected(hwnd);
    log::info!("キー割り当てを読み込みました（{count} 件、{}）", path.display());
    let mut message = format!("{count} 件の割り当てを読み込みました。「保存して閉じる」を押すと使えるようになります。");
    if !problems.is_empty() {
        message.push_str(&format!(
            "\n\nこのうち {} 件は、このままでは使えません（一覧に［誤りあり］と出ます）。選んで直してください。\n",
            problems.len()
        ));
        for line in problems.iter().take(3) {
            message.push('\n');
            message.push_str(line);
        }
        if problems.len() > 3 {
            message.push_str("\n・ほか");
        }
    }
    show_message(hwnd, &message, MB_ICONINFORMATION);
}

/// 「キャンセル」・閉じるボタン: 保存していない変更があれば確かめてから閉じる。
unsafe fn on_close(hwnd: HWND) {
    let changed = CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|ctx| ctx.rules != ctx.loaded))
        || editor_differs(hwnd);
    if changed
        && ui::ask_choice(
            hwnd,
            "保存していない変更があります。",
            &["戻る", "保存せずに閉じる"],
            0,
        ) != Some(1)
    {
        return;
    }
    let _ = DestroyWindow(hwnd);
}
