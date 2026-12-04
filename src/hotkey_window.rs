//! キー割り当て画面。
//!
//! トレイメニューの「キー割り当ての編集...」から開く。左に割り当ての一覧、右に選んだ割り当ての
//! 内容を出す。「新規」で書き始め、内容を書いて「追加」で一覧に足し、一覧で選んで内容を
//! 直したら「上書き」で書き換える。「OK」を押すと `settings.json` の `hotkeys` に書き込み、
//! メインスレッドへ [`TrayMessage::HotkeysSaved`] を送って、その場で使えるようにする
//! （再起動は要らない）。
//!
//! 「書き出す...」「読み込む...」で、割り当てをファイル（JSON）に書き出したり、ほかの PC で
//! 書き出したものを読み込んだりできる（読み込んだものも「OK」を押すまでは使わない）。
//!
//! 割り当ての解釈と検証は [`crate::hotkey_rules`] にあり、Linux でもテストできる。
//! 画面の部品は設定画面と共通（[`crate::ui`]）。

use std::cell::RefCell;
use std::sync::mpsc::Sender;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, IsWindow, MessageBoxW, PostQuitMessage, SetForegroundWindow,
    ShowWindow, IDCANCEL, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION,
    MB_ICONWARNING, MB_YESNOCANCEL, SW_SHOW, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED,
};

use crate::clip_history;
use crate::config::{self, HotkeyRuleSetting};
use crate::hotkey_rules::{self, ActionKind, Field, Rule, Trigger, ACTIONS};
use crate::remap_logic::{self, Hotkey, KEYS};
use crate::text_transform::{self, TRANSFORMS};
use crate::ui::{
    self, combo_index, get_text, is_checked, item, set_checked, set_combo_index, set_text,
    show_message, Item, Kind, SingleWindow, BN_CLICKED, CBN_CLOSEUP, CBN_SELCHANGE, LBN_SELCHANGE,
};
use crate::{process_picker, TrayMessage};

// --- コントロールの ID ---
// 「保存」「キャンセル」は IDOK / IDCANCEL と同じ値（Enter / Esc で押せる）。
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
const ID_UPDATE: i32 = 325;
const ID_PASTE: i32 = 326;
const ID_EXPORT: i32 = 327;
const ID_IMPORT: i32 = 328;
/// 整え方のチェック（[`TRANSFORMS`] の順に 330〜339）。
const ID_TRANSFORM_FIRST: i32 = 330;
const ID_NEW: i32 = 345;

/// 画面の中身の大きさ（96 DPI 基準）。
const CLIENT_W: i32 = 760;
const CLIENT_H: i32 = 536;

/// 対象アプリの選択肢。
const SCOPES: [&str; 2] = ["すべてのアプリ", "指定したアプリだけ"];

/// 画面の構成。並び順がそのまま Tab キーで移る順になる。
const ITEMS: &[Item] = &[
    item(400, Kind::Label, "割り当て（上にあるものが優先）", 12, 8, 300, 22),
    item(ID_LIST, Kind::ListBox, "", 12, 32, 300, 376),
    item(ID_UP, Kind::Button, "上へ(&U)", 12, 416, 68, 28),
    item(ID_DOWN, Kind::Button, "下へ(&W)", 84, 416, 68, 28),
    item(ID_NEW, Kind::Button, "新規(&N)", 172, 416, 68, 28),
    item(ID_DELETE, Kind::Button, "削除(&D)", 244, 416, 68, 28),
    item(ID_EXPORT, Kind::Button, "書き出す(&E)...", 12, 452, 146, 28),
    item(ID_IMPORT, Kind::Button, "読み込む(&I)...", 166, 452, 146, 28),
    // 内容
    item(401, Kind::Group, "割り当ての内容", 324, 8, 424, 436),
    item(ID_ENABLED, Kind::Check, "この割り当てを使う", 336, 30, 400, 22),
    item(402, Kind::Label, "キー", 336, 58, 48, 24),
    item(ID_CTRL, Kind::Check, "Ctrl", 388, 59, 52, 22),
    item(ID_SHIFT, Kind::Check, "Shift", 442, 59, 58, 22),
    item(ID_ALT, Kind::Check, "Alt", 502, 59, 46, 22),
    item(ID_WIN, Kind::Check, "Win", 550, 59, 52, 22),
    item(403, Kind::Label, "+", 606, 58, 14, 24),
    item(ID_KEY, Kind::Combo, "", 622, 58, 114, 300),
    item(404, Kind::Label, "動作", 336, 90, 48, 24),
    item(ID_ACTION, Kind::Combo, "", 388, 90, 348, 300),
    item(ID_VALUE_LABEL, Kind::Label, "", 336, 122, 400, 22),
    item(ID_VALUE, Kind::MultiEdit, "", 336, 146, 400, 64),
    item(ID_HINT, Kind::Note, "", 336, 216, 400, 90),
    // 整え方（「文字を整えて貼り付け」のときだけ、内容の欄と説明の代わりに出す）
    transform_item(0, 336, 146),
    transform_item(1, 336, 170),
    transform_item(2, 336, 194),
    transform_item(3, 336, 218),
    transform_item(4, 336, 242),
    transform_item(5, 538, 146),
    transform_item(6, 538, 170),
    transform_item(7, 538, 194),
    transform_item(8, 538, 218),
    transform_item(9, 538, 242),
    item(ID_PASTE, Kind::Check, "一度に貼り付ける（速い。クリップボードを一時的に使う）", 336, 312, 400, 22),
    item(405, Kind::Label, "引数", 336, 340, 48, 24),
    item(ID_ARGS, Kind::Edit, "", 388, 340, 348, 24),
    item(406, Kind::Label, "対象アプリ", 336, 372, 80, 24),
    item(ID_SCOPE, Kind::Combo, "", 420, 372, 316, 200),
    item(ID_APPS, Kind::Edit, "", 336, 404, 280, 24),
    item(ID_PICK_APP, Kind::Button, "アプリを選ぶ...", 622, 402, 114, 28),
    item(ID_ADD, Kind::Button, "新しい割り当てとして追加(&A)", 324, 452, 208, 28),
    item(ID_UPDATE, Kind::Button, "選んだ割り当てに上書き(&R)", 540, 452, 208, 28),
    // 操作ボタン
    item(407, Kind::Note, "右側で内容を決めて「追加」か「上書き」を押し、最後に「OK」を押すと保存して、すぐに使えるようになります。", 12, 490, 540, 40),
    item(ID_SAVE, Kind::DefaultButton, "OK", 578, 496, 82, 28),
    item(ID_CANCEL, Kind::Button, "キャンセル", 666, 496, 82, 28),
];

/// 整え方のチェック 1 つ分。
const fn transform_item(index: usize, x: i32, y: i32) -> Item {
    item(ID_TRANSFORM_FIRST + index as i32, Kind::Check, TRANSFORMS[index].2, x, y, 198, 22)
}

/// 画面のスレッドが持つ状態。
struct Context {
    tx: Sender<TrayMessage>,
    /// 編集中の割り当て（保存するまで settings.json には書かない）。
    rules: Vec<HotkeyRuleSetting>,
    font: HFONT,
    /// 保存していない変更があるか。
    dirty: bool,
    /// 開いたときの割り当て（保存するときに、ほかの場所で変えられていないかを確かめる）。
    loaded: Vec<HotkeyRuleSetting>,
    /// 右側に出している割り当ての位置（`None` は新しく作るときの初期値）。
    shown: Option<usize>,
    /// 右側に割り当てを出したときの、欄の中身の控え（書き換えられたかを比べる）。
    baseline: String,
    /// 右側に出した割り当てそのもの。この画面で編集しない欄（名前・メモ・除くアプリ・
    /// マクロの手順、この画面で表せないきっかけ）は、ここから引き継いで保存する。
    base: HotkeyRuleSetting,
    /// 右側に割り当てを出したときの、キーの欄（修飾キーとキー）の控え。変えていなければ、
    /// きっかけは `base` のまま保存する（左右の指定やマウスなどを失わないため）。
    base_key: String,
}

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
    let dpi = GetDpiForWindow(hwnd);
    let font = ui::create_ui_font(dpi);
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            tx,
            loaded: rules.clone(),
            shown: (!rules.is_empty()).then_some(0),
            baseline: String::new(),
            base: new_rule(),
            base_key: String::new(),
            rules,
            font,
            dirty: false,
        })
    });

    ui::create_controls(hwnd, ITEMS, font);
    ui::add_combo_items(hwnd, ID_KEY, KEYS.iter().map(|(name, _)| *name));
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

    ui::run_message_loop(hwnd);

    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().take() {
            let _ = DeleteObject(context.font);
        }
    });
}

/// 新しく作るときの初期値。
fn new_rule() -> HotkeyRuleSetting {
    HotkeyRuleSetting {
        hotkey: "Ctrl+Alt+A".into(),
        action: "send_keys".into(),
        ..Default::default()
    }
}

/// 一覧に出す文字。
fn list_texts() -> Vec<String> {
    CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ctx| ctx.rules.iter().map(hotkey_rules::describe).collect())
            .unwrap_or_default()
    })
}

unsafe fn refresh_list(hwnd: HWND, select: Option<usize>) {
    ui::set_list_items(hwnd, ID_LIST, &list_texts(), select);
}

/// 割り当てを右側の欄に入れる。
unsafe fn load_editor(hwnd: HWND, rule: &HotkeyRuleSetting) {
    set_checked(hwnd, ID_ENABLED, rule.enabled);
    // この画面で表せるのは、キーの組み合わせ（左右は問わない）だけ。マウスのきっかけは
    // 修飾キーだけを出す。ほかのきっかけは、キーの欄を変えなければそのまま保存する。
    let hotkey = match Trigger::parse(&rule.hotkey) {
        Ok(Trigger::Key { hotkey, .. } | Trigger::Mouse { hotkey, .. }) => Some(hotkey),
        _ => None,
    };
    set_checked(hwnd, ID_CTRL, hotkey.is_some_and(|h| h.ctrl));
    set_checked(hwnd, ID_SHIFT, hotkey.is_some_and(|h| h.shift));
    set_checked(hwnd, ID_ALT, hotkey.is_some_and(|h| h.alt));
    set_checked(hwnd, ID_WIN, hotkey.is_some_and(|h| h.win));
    let key_index = hotkey
        .and_then(|h| KEYS.iter().position(|(_, vk)| *vk == h.vk))
        .unwrap_or(0);
    set_combo_index(hwnd, ID_KEY, key_index);
    let action_index = ActionKind::from_setting(&rule.action)
        .and_then(|kind| ACTIONS.iter().position(|a| a.kind == kind))
        .unwrap_or(0);
    set_combo_index(hwnd, ID_ACTION, action_index);
    // 複数行の欄は改行を \r\n で渡す。
    set_text(hwnd, ID_VALUE, &rule.value.replace("\r\n", "\n").replace('\n', "\r\n"));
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
    let apps = remap_logic::normalize_app_list(&rule.apps);
    set_combo_index(hwnd, ID_SCOPE, usize::from(!apps.is_empty()));
    set_text(hwnd, ID_APPS, &remap_logic::apps_to_line(&apps));
    update_fields(hwnd);
    let key = key_snapshot(hwnd);
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.base = rule.clone();
            ctx.base_key = key;
        }
    });
    mark_editor_clean(hwnd);
}

/// キーの欄（修飾キーとキー）の中身を、比べられる 1 つの文字にする。
unsafe fn key_snapshot(hwnd: HWND) -> String {
    let mut parts: Vec<String> = [ID_CTRL, ID_SHIFT, ID_ALT, ID_WIN]
        .iter()
        .map(|id| u8::from(is_checked(hwnd, *id)).to_string())
        .collect();
    parts.push(combo_index(hwnd, ID_KEY).map_or(String::new(), |i| i.to_string()));
    parts.join("\u{1f}")
}

/// 右側の欄の中身を、比べられる 1 つの文字にする（検証はしない）。
unsafe fn editor_snapshot(hwnd: HWND) -> String {
    let mut parts: Vec<String> = Vec::new();
    for id in [ID_ENABLED, ID_CTRL, ID_SHIFT, ID_ALT, ID_WIN, ID_PASTE] {
        parts.push(u8::from(is_checked(hwnd, id)).to_string());
    }
    for i in 0..TRANSFORMS.len() {
        parts.push(u8::from(is_checked(hwnd, ID_TRANSFORM_FIRST + i as i32)).to_string());
    }
    for id in [ID_KEY, ID_ACTION, ID_SCOPE] {
        parts.push(combo_index(hwnd, id).map_or(String::new(), |i| i.to_string()));
    }
    for id in [ID_VALUE, ID_ARGS, ID_APPS] {
        parts.push(get_text(hwnd, id));
    }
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

/// 動作に合わせて、内容の欄の見出し・説明と、使える欄を切り替える。
unsafe fn update_fields(hwnd: HWND) {
    let info = &ACTIONS[combo_index(hwnd, ID_ACTION).unwrap_or(0).min(ACTIONS.len() - 1)];
    set_text(
        hwnd,
        ID_VALUE_LABEL,
        info.value_label.unwrap_or("（この動作に設定する内容はありません）"),
    );
    set_text(hwnd, ID_HINT, info.hint);
    // 「文字を整えて貼り付け」では、内容の欄と説明の代わりに整え方のチェックを出す。
    ui::set_visible(hwnd, ID_VALUE, !info.uses_transforms);
    ui::set_visible(hwnd, ID_HINT, !info.uses_transforms);
    for i in 0..TRANSFORMS.len() {
        ui::set_visible(hwnd, ID_TRANSFORM_FIRST + i as i32, info.uses_transforms);
    }
    ui::set_enabled(hwnd, ID_VALUE, info.value_label.is_some());
    ui::set_enabled(hwnd, ID_ARGS, info.uses_args);
    ui::set_enabled(hwnd, ID_PASTE, info.kind == ActionKind::TypeText);
    let some_apps = combo_index(hwnd, ID_SCOPE) == Some(1);
    ui::set_enabled(hwnd, ID_APPS, some_apps);
    ui::set_enabled(hwnd, ID_PICK_APP, some_apps);
}

/// 右側の欄を読み、検証する。誤りがあれば、直すべき欄の ID と理由を返す。
unsafe fn read_editor(hwnd: HWND) -> Result<HotkeyRuleSetting, (i32, String)> {
    let vk = combo_index(hwnd, ID_KEY)
        .and_then(|i| KEYS.get(i))
        .map(|(_, vk)| *vk)
        .unwrap_or(0);
    let hotkey = Hotkey {
        ctrl: is_checked(hwnd, ID_CTRL),
        shift: is_checked(hwnd, ID_SHIFT),
        alt: is_checked(hwnd, ID_ALT),
        win: is_checked(hwnd, ID_WIN),
        vk,
    };
    let info = &ACTIONS[combo_index(hwnd, ID_ACTION).unwrap_or(0).min(ACTIONS.len() - 1)];
    let apps = if combo_index(hwnd, ID_SCOPE) == Some(1) {
        let apps = remap_logic::normalize_apps([get_text(hwnd, ID_APPS).as_str()]);
        if apps.is_empty() {
            return Err((
                ID_APPS,
                "対象アプリを 1 つ以上入力してください（例: EXCEL.EXE）。すべてのアプリで使うときは「すべてのアプリ」を選びます。".into(),
            ));
        }
        apps
    } else {
        Vec::new()
    };
    // この画面で編集しない欄（名前・メモ・除くアプリ・手順）は、出した割り当てから引き継ぐ。
    // キーの欄を変えていなければ、きっかけ（左右の指定やマウスなど）もそのまま使う。
    let (base, base_key) = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ctx| (ctx.base.clone(), ctx.base_key.clone()))
            .unwrap_or_else(|| (new_rule(), String::new()))
    });
    let trigger = if key_snapshot(hwnd) == base_key {
        Trigger::parse(&base.hotkey).map_or_else(|_| base.hotkey.clone(), |t| t.format())
    } else {
        hotkey.format()
    };
    let setting = HotkeyRuleSetting {
        enabled: is_checked(hwnd, ID_ENABLED),
        hotkey: trigger,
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
        ..base
    };
    if let Err(e) = Rule::from_setting(&setting) {
        let id = match e.field {
            Field::Hotkey => ID_KEY,
            // 名前と手順はこの画面に欄が無いので、動作の欄を指す。
            Field::Action | Field::Steps | Field::Name => ID_ACTION,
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

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match (id, code) {
                (ID_LIST, LBN_SELCHANGE) => on_select(hwnd),
                (ID_ACTION | ID_SCOPE, CBN_SELCHANGE | CBN_CLOSEUP) => update_fields(hwnd),
                (ID_ADD, BN_CLICKED) => {
                    on_add(hwnd);
                }
                (ID_UPDATE, BN_CLICKED) => {
                    on_update(hwnd);
                }
                (ID_DELETE, BN_CLICKED) => on_delete(hwnd),
                (ID_NEW, BN_CLICKED) => on_new(hwnd),
                (ID_UP, BN_CLICKED) => on_move(hwnd, -1),
                (ID_DOWN, BN_CLICKED) => on_move(hwnd, 1),
                (ID_EXPORT, BN_CLICKED) => on_export(hwnd),
                (ID_IMPORT, BN_CLICKED) => on_import(hwnd),
                (ID_PICK_APP, BN_CLICKED) => on_pick_app(hwnd),
                (ID_SAVE, BN_CLICKED) => on_save(hwnd),
                (ID_CANCEL, BN_CLICKED) => on_close(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            on_close(hwnd);
            LRESULT(0)
        }
        ui::WM_APP_FORCE_CLOSE => {
            let _ = DestroyWindow(hwnd);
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
        WM_DESTROY => {
            WINDOW.set_window(HWND::default());
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 一覧で選んだ割り当てを右側に出す。
unsafe fn on_select(hwnd: HWND) {
    let shown = CONTEXT.with(|c| c.borrow().as_ref().and_then(|ctx| ctx.shown));
    if ui::list_index(hwnd, ID_LIST) != shown
        && editor_differs(hwnd)
        && !ui::ask_yes_no(
            hwnd,
            "右側で変更した内容が、まだ一覧に反映されていません。\n\
             変更を捨てて、選んだ割り当てを表示しますか？",
        )
    {
        // 選び直す前の行に戻す（右側の変更を残す）。
        refresh_list(hwnd, shown);
        return;
    }
    show_selected(hwnd);
}

/// 「新規」: 一覧の選択を外し、右側を新しい割り当ての初期値にする。
unsafe fn on_new(hwnd: HWND) {
    if editor_differs(hwnd)
        && !ui::ask_yes_no(
            hwnd,
            "右側で変更した内容が、まだ一覧に反映されていません。\n\
             変更を捨てて、新しい割り当てを書き始めますか？",
        )
    {
        return;
    }
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.shown = None;
        }
    });
    refresh_list(hwnd, None);
    load_editor(hwnd, &new_rule());
    ui::focus(hwnd, ID_KEY);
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

/// 右側の内容を、新しい割り当てとして一覧の最後に足す。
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
        ctx.dirty = true;
        ctx.shown = Some(ctx.rules.len() - 1);
        Some(ctx.rules.len() - 1)
    });
    refresh_list(hwnd, index);
    mark_editor_clean(hwnd);
    true
}

/// 一覧で選んでいる割り当てを、右側の内容で書き換える。
unsafe fn on_update(hwnd: HWND) -> bool {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        show_message(
            hwnd,
            "上書きする割り当てを、左の一覧で選んでください。新しく足すときは「新しい割り当てとして追加」を押します。",
            MB_ICONWARNING,
        );
        return false;
    };
    let setting = match read_editor(hwnd) {
        Ok(setting) => setting,
        Err((id, message)) => {
            ui::report_invalid(hwnd, id, &message);
            return false;
        }
    };
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            if let Some(rule) = ctx.rules.get_mut(index) {
                *rule = setting;
                ctx.dirty = true;
                ctx.shown = Some(index);
            }
        }
    });
    refresh_list(hwnd, Some(index));
    mark_editor_clean(hwnd);
    true
}

/// 一覧で選んでいる割り当てを消す。
unsafe fn on_delete(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let next = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        if index >= ctx.rules.len() {
            return None;
        }
        ctx.rules.remove(index);
        ctx.dirty = true;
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
            }
        });
        mark_editor_clean(hwnd);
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
        ctx.dirty = true;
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
    }
}

/// 「保存」: 同じキーの重なりを確かめて settings.json に書き、メインスレッドへ反映を頼んで閉じる。
unsafe fn on_save(hwnd: HWND) {
    // 右側を書き換えたまま「更新」「追加」を押し忘れていないか確かめる（押し忘れると、その変更は
    // 保存されないため）。反映しようとして入力に誤りがあれば、保存をやめて直してもらう。
    if editor_differs(hwnd) {
        let selected = ui::list_index(hwnd, ID_LIST).is_some();
        let question = if selected {
            "右側で変更した内容が、まだ一覧に反映されていません。\n\
             選んでいる割り当てに反映してから保存しますか？\n\n\
             「いいえ」を選ぶと、右側の変更は保存しません。"
        } else {
            "右側に書いた割り当てが、まだ一覧に追加されていません。\n\
             新しい割り当てとして追加してから保存しますか？\n\n\
             「いいえ」を選ぶと、右側の内容は保存しません。"
        };
        if ui::ask_yes_no(hwnd, question) {
            if !IsWindow(hwnd).as_bool() {
                return;
            }
            let applied = if selected { on_update(hwnd) } else { on_add(hwnd) };
            if !applied {
                return;
            }
        }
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
        && !ui::ask_yes_no(
            hwnd,
            "この画面を開いたあとで、キー割り当てがほかの場所で変えられています\n\
             （設定の読み込みなど）。この画面の内容で上書きしますか？",
        )
    {
        return;
    }
    // 値貼り付けのキーは、開いたあとで設定画面で変えられていることがあるので読み直す。
    let remap = (
        Hotkey::from_setting(&saved.remap.hotkey).0,
        remap_logic::effective_target_apps(&saved.remap.target_apps),
    );
    if let Some(message) = hotkey_rules::find_conflict(&rules, (remap.0, &remap.1)) {
        show_message(hwnd, &message, MB_ICONWARNING);
        return;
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
    if let Err(e) = config::save_hotkeys(&rules) {
        log::error!("キー割り当ての保存に失敗: {e}");
        show_message(hwnd, &format!("キー割り当てを保存できませんでした。\n\n{e}"), MB_ICONERROR);
        return;
    }
    log::info!("キー割り当てを保存しました（{} 件）", rules.len());
    let _ = tx.send(TrayMessage::HotkeysSaved(rules));
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.dirty = false;
        }
    });
    let _ = DestroyWindow(hwnd);
}

/// 書き出し・読み込みで選べるファイルの種類。
const FILE_FILTER: &str = "キー割り当て (*.json)\0*.json\0すべてのファイル (*.*)\0*.*\0";

/// 「書き出す...」: 一覧にある割り当て（保存前のものも含む）をファイルに書き出す。
unsafe fn on_export(hwnd: HWND) {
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
/// 後ろに足すか、今の一覧と置き換える。「保存」を押すまでは使わない。
unsafe fn on_import(hwnd: HWND) {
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
        let text = ui::wide(&format!(
            "{} 件の割り当てを読み込みます。\n\n\
             「はい」: 今の {current} 件の後ろに足す\n\
             「いいえ」: 今の割り当てを消して、読み込んだものに置き換える",
            imported.len()
        ));
        match MessageBoxW(
            hwnd,
            windows::core::PCWSTR(text.as_ptr()),
            w!("アタイの貼り付け"),
            MB_YESNOCANCEL | MB_ICONQUESTION,
        ) {
            IDCANCEL => return,
            answer => answer == IDYES,
        }
    };
    let count = imported.len();
    let unusable = imported.iter().filter(|r| Rule::from_setting(r).is_err()).count();
    let first = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        if !append {
            ctx.rules.clear();
        }
        let first = ctx.rules.len();
        ctx.rules.extend(imported);
        ctx.dirty = true;
        Some(first)
    });
    refresh_list(hwnd, first);
    show_selected(hwnd);
    log::info!("キー割り当てを読み込みました（{count} 件、{}）", path.display());
    let mut message = format!("{count} 件の割り当てを読み込みました。「OK」を押すと保存して、使えるようになります。");
    if unusable > 0 {
        message.push_str(&format!(
            "\n\nこのうち {unusable} 件は、このままでは使えません（一覧に［誤りあり］と出ます）。選んで直してください。"
        ));
    }
    show_message(hwnd, &message, MB_ICONINFORMATION);
}

/// 「キャンセル」・閉じるボタン: 保存していない変更があれば確かめてから閉じる。
unsafe fn on_close(hwnd: HWND) {
    let dirty = CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|ctx| ctx.dirty))
        || editor_differs(hwnd);
    if dirty
        && !ui::ask_yes_no(
            hwnd,
            "保存していない変更があります。保存せずに閉じますか？",
        )
    {
        return;
    }
    let _ = DestroyWindow(hwnd);
}
