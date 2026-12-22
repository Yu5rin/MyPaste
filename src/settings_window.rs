//! 設定画面。
//!
//! トレイメニューの「設定...」から開く。7 つのタブ（ページ）に分けてあり、「OK」か「適用」を
//! 押すと `settings.json` に書き込み、メインスレッドへ [`TrayMessage::SettingsSaved`] を送って
//! その場で反映させる（再起動は要らない）。「適用」は閉じずに保存する。保存していない変更が
//! あるまま閉じようとしたら、確かめる。
//!
//! - 全般: 自動起動、更新の確認（起動時・起動している間の数時間おき）と、新しいバージョンが
//!   見つかったときの動き、ログ（`log.txt`）、設定の書き出し・読み込み、既定値に戻す
//! - 値貼り付け: 押すキー（Ctrl / Shift / Alt / Win + キー）と、対象アプリ（実行ファイル名）
//! - 入力モード: 表示の ON/OFF、切り替えたときの大きな表示（位置、配色、表示時間と
//!   フェードアウトの時間（秒）、大きさ、不透明度。試しに表示できる）、全画面のアプリでは出さない
//! - 入力モードの印: いまの入力モードを示す小さな印の位置、大きさ、不透明度、表示するとき
//! - アプリ別: アプリに切り替えたときに、自動で入れる入力モード（日本語・英字）の一覧
//! - 履歴の一覧: クリップボードの履歴の ON/OFF、一覧を出す操作（キーの組み合わせ、
//!   Ctrl・Shift・Alt の 2 回押し）、一覧の見た目、貼り付けるときの動き
//! - 履歴の保存: 残す件数、終了後も残すか、履歴に残さないアプリ、履歴の削除
//!
//! 「入力モードの印」と「履歴の保存」の欄は、別のタブのチェックが OFF だと使えない。その場で ON に
//! できるよう、同じチェックの写し（[`ID_BADGE_PARENT`]・[`ID_CH_PARENT`]）を上に置いている。
//!
//! タブは見出しの並びだけを使い、すべてのコントロールを同じ画面の上に作って、選ばれた
//! ページのものだけを見せる（[`show_page`]）。
//!
//! 外部のクレートを足さず、Win32 の標準コントロール（ボタン・エディット・コンボボックス）
//! だけで組み立てている。画面は専用スレッドで動かし、メインスレッドのメニュー処理を
//! 止めない。高 DPI（Per-Monitor V2）に対応し、モニター間を移動したときは
//! `WM_DPICHANGED` で配置と文字の大きさを作り直す。
//!
//! 入力の解析と検証は [`crate::remap_logic`] / [`crate::ime_logic`] / [`crate::settings_logic`] にあり、Linux でも
//! テストできる。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::Controls::NMHDR;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgCtrlID, GetDlgItem, IsWindow,
    DefWindowProcW, DestroyWindow, PostQuitMessage, SetForegroundWindow, ShowWindow, WM_CLOSE,
    WM_NOTIFY,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, SW_SHOW, SW_SHOWNORMAL, WM_COMMAND,
    WM_DESTROY, WM_DPICHANGED,
};

use crate::clip_history::{self, MenuPosition, Theme as HistoryTheme, Trigger};
use crate::config::{
    self, AppImeModeSetting, ClipboardHistorySettings, ImeIndicatorSettings, Settings,
};
use crate::hotkey_rules;
use crate::ime_indicator::{Params, Timing};
use crate::ime_logic::{
    self, AppImeMode, AppModeRule, Badge, BadgeWhen, Position, Theme, FADE_MS_MAX, FADE_MS_MIN, HOLD_MS_MAX, HOLD_MS_MIN, OPACITY_MAX,
    OPACITY_MIN, SIZE_MAX, SIZE_MIN,
};
use crate::remap_logic::{self, Hotkey, KEYS};
use crate::update_logic::UpdateMode;
use crate::ui::{
    self, combo_index, get_text, is_checked, item, parse_in_range, report_invalid, set_checked,
    set_combo_index, set_text, show_message, wide, Item, Kind, SingleWindow, BN_CLICKED,
    CBN_CLOSEUP, CBN_SELCHANGE, EN_CHANGE, LBN_SELCHANGE,
};
use crate::settings_logic::{errors_text, history_note, value_or_saved};
use crate::{actions, ime_indicator, logging, process_picker, startup, TrayMessage};

// --- コントロールの ID ---
// 「保存」「キャンセル」は IDOK / IDCANCEL と同じ値にして、Enter / Esc で押せるようにする
// （IsDialogMessageW がそのように送ってくる）。
const ID_SAVE: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_CTRL: i32 = 101;
const ID_SHIFT: i32 = 102;
const ID_ALT: i32 = 103;
const ID_KEY: i32 = 104;
const ID_APPS: i32 = 105;
const ID_IME_ENABLED: i32 = 110;
const ID_HOLD: i32 = 111;
const ID_SIZE: i32 = 112;
const ID_FADE: i32 = 114;
const ID_POSITION: i32 = 115;
const ID_THEME: i32 = 116;
const ID_OPACITY: i32 = 117;
const ID_FULLSCREEN: i32 = 118;
const ID_LOG: i32 = 122;
const ID_OPEN_LOG: i32 = 123;
const ID_PREVIEW: i32 = 113;
const ID_STARTUP: i32 = 120;
const ID_UPDATE: i32 = 121;
const ID_UPDATE_PERIODIC: i32 = 124;
const ID_UPDATE_MODE: i32 = 125;
const ID_OPEN_FOLDER: i32 = 130;
const ID_DEFAULTS: i32 = 131;
const ID_CH_ENABLED: i32 = 140;
const ID_CH_TRIGGER: i32 = 141;
const ID_CH_CTRL: i32 = 142;
const ID_CH_SHIFT: i32 = 143;
const ID_CH_ALT: i32 = 144;
const ID_CH_WIN: i32 = 145;
const ID_CH_KEY: i32 = 146;
const ID_CH_INTERVAL: i32 = 147;
const ID_CH_MAX: i32 = 148;
const ID_CH_POSITION: i32 = 149;
const ID_CH_KEEP: i32 = 150;
const ID_CH_CLEAR: i32 = 151;
const ID_CH_WIDTH: i32 = 152;
const ID_CH_OPACITY: i32 = 153;
const ID_CH_PAGE: i32 = 154;
const ID_CH_THEME: i32 = 155;
const ID_CH_MOVE_TOP: i32 = 156;
const ID_CH_EXCLUDE: i32 = 157;
const ID_EXPORT: i32 = 160;
const ID_IMPORT: i32 = 161;
const ID_PICK_APP: i32 = 162;
const ID_CH_PICK_EXCLUDE: i32 = 163;
const ID_CH_KEY_LABEL: i32 = 164;
const ID_CH_PLUS: i32 = 165;
const ID_CH_INTERVAL_LABEL: i32 = 166;
const ID_CH_INTERVAL_UNIT: i32 = 167;
const ID_HELP: i32 = 168;
const ID_WIN: i32 = 169;
const ID_APPLY: i32 = 170;
const ID_TABS: i32 = 171;
const ID_BADGE: i32 = 180;
const ID_BADGE_SIZE: i32 = 181;
const ID_FLASH: i32 = 182;
const ID_CH_IMAGES: i32 = 183;
const ID_CH_KEEP_OPEN: i32 = 184;
const ID_BADGE_WHEN: i32 = 185;
const ID_BADGE_HOLD: i32 = 186;
const ID_BADGE_OPACITY: i32 = 187;
const ID_BADGE_IBEAM: i32 = 188;
const ID_BADGE_ENABLED: i32 = 189;
const ID_BADGE_KEEP: i32 = 190;
const ID_NO_CAPTURE: i32 = 191;
const ID_AM_ENABLED: i32 = 192;
const ID_AM_LIST: i32 = 193;
const ID_AM_APP: i32 = 194;
const ID_AM_PICK: i32 = 195;
const ID_AM_MODE: i32 = 196;
const ID_AM_ADD: i32 = 197;
const ID_AM_REMOVE: i32 = 198;
/// 「入力モード」タブの ID_IME_ENABLED の写し。
const ID_BADGE_PARENT: i32 = 300;
/// 「履歴の一覧」タブの ID_CH_ENABLED の写し。
const ID_CH_PARENT: i32 = 301;
const ID_CH_NOTE: i32 = 302;
const ID_CH_PARENT_NOTE: i32 = 303;

/// 履歴の一覧を出すキー割り当てがあるかどうかが変わったことを、画面に知らせるメッセージ。
const WM_APP_HISTORY_ASSIGNED: u32 = ui::WM_APP_FORCE_CLOSE + 1;

/// 画面の中身の大きさ（96 DPI 基準）。ノート PC（1366x768、表示 150%）でも収まる大きさにする。
const CLIENT_W: i32 = 560;
const CLIENT_H: i32 = 424;

/// タブの見出し（[`PAGES`] と同じ順）。
const TAB_NAMES: [&str; 7] = [
    "全般",
    "値貼り付け",
    "入力モード",
    "入力モードの印",
    "アプリ別",
    "履歴の一覧",
    "履歴の保存",
];

/// どのページでも出すもの（タブ。作る順が Tab キーで移る順になるので、最初に作る）。
const HEAD: &[Item] = &[item(ID_TABS, Kind::Tabs, "", 8, 8, 544, 28)];

/// どのページでも出すもの（下のボタン。最後に作る）。
const FOOT: &[Item] = &[
    item(ID_HELP, Kind::Button, "使い方を開く(&H)", 12, 384, 130, 28),
    item(ID_SAVE, Kind::DefaultButton, "OK", 284, 384, 84, 28),
    item(ID_CANCEL, Kind::Button, "キャンセル", 374, 384, 84, 28),
    item(ID_APPLY, Kind::Button, "適用(&A)", 464, 384, 84, 28),
];

// 見出しや枠など、ID で触らないものは 200 番台の通し番号にしている。欄と同じ行の見出し・単位は、
// 欄と一緒に灰色にする（[`set_field_enabled`]）。
//
// アクセスキー（かっこの中の文字）は、同じページと下のボタンで重ならないようにする。見出しに付けた
// ものは、次に作るコントロールへ移るので、見出しの直後に欄を置く。

/// 「全般」のページ。
const PAGE_GENERAL: &[Item] = &[
    item(200, Kind::Group, "起動と更新", 12, 42, 536, 128),
    item(ID_STARTUP, Kind::Check, "Windows の起動時に自動で実行する(&S)", 24, 60, 512, 22),
    item(ID_UPDATE, Kind::Check, "起動時に新しいバージョンを確認する(&U)", 24, 84, 512, 22),
    item(ID_UPDATE_PERIODIC, Kind::Check, "起動している間も 6 時間おきに確認する(&T)", 24, 108, 512, 22),
    item(201, Kind::Label, "新しいバージョンが見つかったら(&V)", 24, 134, 210, 24),
    item(ID_UPDATE_MODE, Kind::Combo, "", 238, 134, 200, 200),
    item(202, Kind::Group, "ログ（トラブル調査用）", 12, 174, 536, 54),
    item(ID_LOG, Kind::Check, "動作のログを保存する（log.txt）(&G)", 24, 195, 370, 22),
    item(ID_OPEN_LOG, Kind::Button, "ログを開く(&L)", 416, 192, 120, 28),
    item(203, Kind::Group, "設定の引っ越しとバックアップ", 12, 232, 536, 108),
    item(204, Kind::Note, "設定・キー割り当て・定型文を 1 つのファイルにまとめます。新しい PC では、このアプリを置いてから「読み込む」を押します（履歴の中身は含みません）。", 24, 252, 512, 42),
    item(ID_EXPORT, Kind::Button, "書き出す(&E)...", 24, 300, 120, 28),
    item(ID_IMPORT, Kind::Button, "読み込む(&I)...", 150, 300, 120, 28),
    item(ID_OPEN_FOLDER, Kind::Button, "設定フォルダーを開く(&F)", 356, 300, 180, 28),
    item(ID_DEFAULTS, Kind::Button, "すべて既定値に戻す(&R)...", 12, 348, 190, 28),
];

/// 「値貼り付け」のページ。
const PAGE_REMAP: &[Item] = &[
    item(210, Kind::Note, "対象アプリで下のキーを押すと、値貼り付け（Ctrl+Shift+V）を送ります。Excel で、書式を付けずに値だけを貼り付けるのに使います。", 16, 46, 528, 38),
    item(211, Kind::Group, "押すキー", 12, 88, 536, 58),
    item(215, Kind::Label, "キー(&K)", 24, 110, 112, 24),
    item(ID_CTRL, Kind::Check, "Ctrl", 140, 111, 58, 22),
    item(ID_SHIFT, Kind::Check, "Shift", 200, 111, 64, 22),
    item(ID_ALT, Kind::Check, "Alt", 266, 111, 52, 22),
    item(ID_WIN, Kind::Check, "Win", 320, 111, 56, 22),
    item(212, Kind::Label, "+", 380, 110, 16, 24),
    item(ID_KEY, Kind::Combo, "", 400, 110, 136, 300),
    item(213, Kind::Group, "対象アプリ", 12, 152, 536, 224),
    item(214, Kind::Label, "アプリの実行ファイル名を 1 行に 1 つ（例: EXCEL.EXE）(&N)", 24, 172, 366, 24),
    item(ID_APPS, Kind::MultiEdit, "", 24, 204, 512, 160),
    item(ID_PICK_APP, Kind::Button, "アプリを選ぶ(&B)...", 396, 170, 140, 28),
];

/// 小さな印を表示する位置の選択肢（表示するかどうかは、チェックボックスで決める）。
const BADGE_PLACES: [(Badge, &str); 2] = [
    (Badge::Caret, "入力位置の横（分からないときはマウスの横）"),
    (Badge::Mouse, "マウスカーソルの横"),
];

/// 「入力モード」のページ。
const PAGE_IME: &[Item] = &[
    item(ID_IME_ENABLED, Kind::Check, "入力モード（あ / A）を表示する（メニューの「入力モードを表示する」と同じ）(&V)", 16, 44, 528, 22),
    item(220, Kind::Group, "切り替えたとき", 12, 70, 536, 224),
    item(ID_FLASH, Kind::Check, "切り替えたときに、画面に大きく表示する(&S)", 24, 90, 512, 22),
    item(221, Kind::Label, "表示する位置(&L)", 24, 118, 112, 24),
    item(ID_POSITION, Kind::Combo, "", 140, 118, 200, 200),
    item(222, Kind::Label, "配色(&C)", 24, 146, 112, 24),
    item(ID_THEME, Kind::Combo, "", 140, 146, 200, 200),
    item(223, Kind::Label, "表示時間(&T)", 24, 174, 112, 24),
    item(ID_HOLD, Kind::Edit, "", 140, 174, 70, 24),
    item(224, Kind::Label, "秒（0.1〜5）", 216, 174, 300, 24),
    item(225, Kind::Label, "フェードアウト(&F)", 24, 202, 112, 24),
    item(ID_FADE, Kind::Edit, "", 140, 202, 70, 24),
    item(226, Kind::Label, "秒（0〜2。0 ですぐに消す）", 216, 202, 300, 24),
    item(227, Kind::Label, "大きさ(&Z)", 24, 230, 112, 24),
    item(ID_SIZE, Kind::NumberEdit, "", 140, 230, 70, 24),
    item(228, Kind::Label, "px（40〜600）", 216, 230, 150, 24),
    item(229, Kind::Label, "不透明度(&O)", 24, 258, 112, 24),
    item(ID_OPACITY, Kind::NumberEdit, "", 140, 258, 70, 24),
    item(230, Kind::Label, "%（30〜100）", 216, 258, 150, 24),
    item(ID_PREVIEW, Kind::Button, "大きな表示を試す(&P)", 376, 256, 160, 28),
    item(231, Kind::Group, "大きな表示と小さな印の両方", 12, 300, 536, 70),
    item(ID_FULLSCREEN, Kind::Check, "全画面のアプリでは表示しない(&G)", 24, 318, 512, 22),
    item(ID_NO_CAPTURE, Kind::Check, "スクリーンショット・画面共有に写さない(&N)", 24, 342, 512, 22),
];

/// 「入力モードの印」のページ。
const PAGE_BADGE: &[Item] = &[
    item(ID_BADGE_PARENT, Kind::Check, "入力モード（あ / A）を表示する(&V)", 16, 44, 528, 22),
    item(241, Kind::Note, "「入力モード」タブのチェックと同じ設定です。OFF の間、下の欄は使えません。", 16, 68, 528, 18),
    item(232, Kind::Group, "小さな印", 12, 94, 536, 246),
    item(ID_BADGE_ENABLED, Kind::Check, "いまの入力モードを、小さな印で表示する(&S)", 24, 114, 512, 22),
    item(233, Kind::Label, "表示する位置(&L)", 24, 142, 112, 24),
    item(ID_BADGE, Kind::Combo, "", 140, 142, 320, 200),
    item(234, Kind::Label, "大きさ(&Z)", 24, 170, 112, 24),
    item(ID_BADGE_SIZE, Kind::NumberEdit, "", 140, 170, 70, 24),
    item(235, Kind::Label, "px（12〜48）", 216, 170, 300, 24),
    item(236, Kind::Label, "不透明度(&O)", 24, 198, 112, 24),
    item(ID_BADGE_OPACITY, Kind::NumberEdit, "", 140, 198, 70, 24),
    item(237, Kind::Label, "%（20〜100）", 216, 198, 300, 24),
    item(238, Kind::Label, "表示するとき(&W)", 24, 226, 112, 24),
    item(ID_BADGE_WHEN, Kind::Combo, "", 140, 226, 240, 200),
    item(239, Kind::Label, "表示時間(&T)", 24, 254, 112, 24),
    item(ID_BADGE_HOLD, Kind::Edit, "", 140, 254, 70, 24),
    item(240, Kind::Label, "秒（0.2〜10。「出し続ける」では使いません）", 216, 254, 320, 24),
    item(ID_BADGE_KEEP, Kind::Check, "入力位置では出し続ける（「おまかせ」のとき）(&K)", 24, 282, 512, 22),
    item(ID_BADGE_IBEAM, Kind::Check, "マウスカーソルが I の形のときも表示する（「おまかせ」のとき）(&I)", 24, 306, 512, 22),
];

/// 「アプリ別」のページ。
const PAGE_APP_MODES: &[Item] = &[
    item(ID_AM_ENABLED, Kind::Check, "アプリに切り替えたときに、入力モードを自動で切り替える(&S)", 16, 44, 528, 22),
    item(260, Kind::Note, "切り替えたあとは自由に変えられます。入力モードの表示が OFF でも使えます。", 16, 70, 528, 18),
    item(261, Kind::Group, "アプリと入力モード", 12, 94, 536, 282),
    item(ID_AM_LIST, Kind::ListBox, "", 24, 114, 512, 154),
    item(262, Kind::Label, "実行ファイル名(&F)", 24, 276, 112, 24),
    item(ID_AM_APP, Kind::Edit, "", 140, 276, 240, 24),
    item(ID_AM_PICK, Kind::Button, "アプリを選ぶ(&B)...", 386, 274, 150, 28),
    item(263, Kind::Label, "入力モード(&M)", 24, 308, 112, 24),
    item(ID_AM_MODE, Kind::Combo, "", 140, 308, 240, 200),
    item(ID_AM_ADD, Kind::Button, "追加(&N)", 386, 306, 72, 28),
    item(ID_AM_REMOVE, Kind::Button, "削除(&D)", 464, 306, 72, 28),
    item(264, Kind::Note, "一覧の行を選んで「追加」を押すと、入力モードを置き換えます。管理者として実行しているアプリなどでは、切り替わりません。", 24, 338, 512, 34),
];

/// 「履歴の一覧」のページ。
const PAGE_HISTORY: &[Item] = &[
    item(ID_CH_ENABLED, Kind::Check, "コピーした文字や画像を履歴に残し、一覧から選んで貼り付ける(&V)", 16, 44, 528, 22),
    item(ID_CH_NOTE, Kind::Note, "", 16, 68, 528, 18),
    item(270, Kind::Group, "一覧を出す操作", 12, 88, 536, 86),
    item(271, Kind::Label, "操作(&T)", 24, 108, 112, 24),
    item(ID_CH_TRIGGER, Kind::Combo, "", 140, 108, 396, 200),
    // キーの組み合わせのときはキーの欄を、2 回押しのときは間隔の欄を、同じ行に出し分ける。
    item(ID_CH_KEY_LABEL, Kind::Label, "キー(&K)", 24, 138, 112, 24),
    item(ID_CH_CTRL, Kind::Check, "Ctrl", 140, 139, 58, 22),
    item(ID_CH_SHIFT, Kind::Check, "Shift", 200, 139, 64, 22),
    item(ID_CH_ALT, Kind::Check, "Alt", 266, 139, 52, 22),
    item(ID_CH_WIN, Kind::Check, "Win", 320, 139, 56, 22),
    item(ID_CH_PLUS, Kind::Label, "+", 380, 138, 16, 24),
    item(ID_CH_KEY, Kind::Combo, "", 400, 138, 136, 300),
    item(ID_CH_INTERVAL_LABEL, Kind::Label, "2 回押しの間隔(&I)", 24, 138, 112, 24),
    item(ID_CH_INTERVAL, Kind::Edit, "", 140, 138, 70, 24),
    item(ID_CH_INTERVAL_UNIT, Kind::Label, "秒以内（0.2〜1）", 216, 138, 300, 24),
    item(272, Kind::Group, "一覧の見た目", 12, 178, 536, 130),
    item(273, Kind::Label, "表示する位置(&L)", 24, 196, 112, 24),
    item(ID_CH_POSITION, Kind::Combo, "", 140, 196, 240, 200),
    item(274, Kind::Label, "配色(&C)", 24, 223, 112, 24),
    item(ID_CH_THEME, Kind::Combo, "", 140, 223, 240, 200),
    item(275, Kind::Label, "幅(&W)", 24, 250, 112, 24),
    item(ID_CH_WIDTH, Kind::NumberEdit, "", 140, 250, 70, 24),
    item(276, Kind::Label, "px（200〜600）", 216, 250, 100, 24),
    item(277, Kind::Label, "不透明度(&O)", 326, 250, 80, 24),
    item(ID_CH_OPACITY, Kind::NumberEdit, "", 410, 250, 44, 24),
    item(278, Kind::Label, "%（30〜100）", 458, 250, 84, 24),
    item(279, Kind::Label, "1 ページの件数(&N)", 24, 277, 112, 24),
    item(ID_CH_PAGE, Kind::NumberEdit, "", 140, 277, 70, 24),
    item(280, Kind::Label, "件（10〜40）", 216, 277, 300, 24),
    item(281, Kind::Group, "貼り付けるとき", 12, 310, 536, 66),
    item(ID_CH_KEEP_OPEN, Kind::Check, "貼り付けても、一覧を出したままにする（Esc で閉じる）(&S)", 24, 327, 512, 22),
    item(ID_CH_MOVE_TOP, Kind::Check, "一覧から貼り付けたものを、いちばん上に移す(&U)", 24, 350, 512, 22),
];

/// 「履歴の保存」のページ。
const PAGE_HISTORY_SAVE: &[Item] = &[
    item(ID_CH_PARENT, Kind::Check, "コピーした文字や画像を履歴に残し、一覧から選んで貼り付ける(&V)", 16, 44, 528, 22),
    item(ID_CH_PARENT_NOTE, Kind::Note, "", 16, 68, 528, 18),
    item(286, Kind::Group, "残すもの", 12, 92, 536, 104),
    item(282, Kind::Label, "残す件数(&N)", 24, 112, 112, 24),
    item(ID_CH_MAX, Kind::NumberEdit, "", 140, 112, 70, 24),
    item(283, Kind::Label, "件（10〜10000）", 216, 112, 126, 24),
    item(ID_CH_CLEAR, Kind::Button, "ピン留め以外を削除(&D)...", 346, 110, 190, 28),
    item(ID_CH_KEEP, Kind::Check, "アプリを終了しても履歴を残す（暗号化して保存）(&K)", 24, 142, 512, 22),
    item(ID_CH_IMAGES, Kind::Check, "画像（スクリーンショットなど）も履歴に残す（合計 500 MB まで）(&I)", 24, 166, 512, 22),
    item(284, Kind::Group, "履歴に残さないアプリ", 12, 202, 536, 174),
    item(285, Kind::Label, "アプリの実行ファイル名を 1 行に 1 つ（例: EXCEL.EXE）(&X)", 24, 222, 366, 24),
    item(ID_CH_EXCLUDE, Kind::MultiEdit, "", 24, 254, 512, 110),
    item(ID_CH_PICK_EXCLUDE, Kind::Button, "アプリを選ぶ(&B)...", 396, 220, 140, 28),
];

/// ページ（[`TAB_NAMES`] と同じ順）。
const PAGES: [&[Item]; 7] = [
    PAGE_GENERAL,
    PAGE_REMAP,
    PAGE_IME,
    PAGE_BADGE,
    PAGE_APP_MODES,
    PAGE_HISTORY,
    PAGE_HISTORY_SAVE,
];

/// すべてのコントロール（作る順 = Tab キーで移る順）。
fn all_items() -> Vec<Item> {
    HEAD.iter()
        .chain(PAGES.iter().flat_map(|page| page.iter()))
        .chain(FOOT.iter())
        .copied()
        .collect()
}

/// そのコントロールがあるページ。
fn page_of(id: i32) -> Option<usize> {
    PAGES.iter().position(|page| page.iter().any(|item| item.id == id))
}

/// 選ばれているタブのページだけを見せる。
unsafe fn show_page(hwnd: HWND, index: usize) {
    // 隠すページの欄にいたら、タブへ移る（見えない欄にキーの入力が届かないように）。
    if page_of(GetDlgCtrlID(GetFocus())).is_some_and(|page| page != index) {
        ui::focus(hwnd, ID_TABS);
    }
    for (i, page) in PAGES.iter().enumerate() {
        for item in page.iter() {
            ui::set_visible(hwnd, item.id, i == index);
        }
    }
    if page_of(ID_CH_TRIGGER) == Some(index) {
        // 履歴の一覧のページは、出す操作に合わせてキーの欄・間隔の欄を出し分ける。
        update_history_fields(hwnd);
    }
}

/// 欄を使える・使えない（灰色）にする。同じ行の見出しと単位も一緒に灰色にする。
unsafe fn set_field_enabled(hwnd: HWND, id: i32, enabled: bool) {
    ui::set_enabled(hwnd, id, enabled);
    let Some(page) = page_of(id).map(|page| PAGES[page]) else {
        return;
    };
    let Some(field) = page.iter().find(|item| item.id == id) else {
        return;
    };
    // 同じ行でも、ボタンは見出しより少し上に置いている。
    for label in page.iter().filter(|item| matches!(item.kind, Kind::Label)) {
        if (label.y - field.y).abs() < 6 {
            ui::set_enabled(hwnd, label.id, enabled);
        }
    }
}

/// 入力の誤り（直すべきコントロールの ID と、説明）。
type InputError = (i32, String);

/// 誤りがあれば `errors` に足し、代わりの値を返す（誤りをまとめて知らせられるよう、続けて読む。
/// 誤りがあるうちは、読んだ値は使わない）。
fn collect<T>(errors: &mut Vec<InputError>, result: Result<T, InputError>, fallback: T) -> T {
    result.unwrap_or_else(|error| {
        errors.push(error);
        fallback
    })
}

/// 入力の誤りをまとめて知らせる。最初の欄のあるページへ切り替えてから、その欄に移る。
unsafe fn report_errors(hwnd: HWND, mut errors: Vec<InputError>) {
    // 画面の並びの順にする（同じ欄の誤りは、見つけた順のまま）。
    let items = all_items();
    errors.sort_by_key(|(id, _)| items.iter().position(|item| item.id == *id));
    let Some(&(id, _)) = errors.first() else {
        return;
    };
    let named: Vec<(&str, &str)> = errors
        .iter()
        .map(|(id, message)| (page_of(*id).map_or("", |page| TAB_NAMES[page]), message.as_str()))
        .collect();
    if let Some(page) = page_of(id) {
        ui::set_tab_index(hwnd, ID_TABS, page);
        show_page(hwnd, page);
    }
    report_invalid(hwnd, id, &errors_text(&named));
}

/// 画面に表示する値。
struct Form {
    hotkey: Hotkey,
    target_apps: Vec<String>,
    ime_enabled: bool,
    ime: Params,
    startup: bool,
    check_update: bool,
    /// 動いている間に確認する間隔（時間）。0 なら確認しない。
    update_every_hours: u64,
    update_mode: UpdateMode,
    log: bool,
    history: ClipboardHistorySettings,
}

impl Form {
    fn from_settings(settings: &Settings, startup: bool) -> Form {
        let (hotkey, _) = Hotkey::from_setting(&settings.remap.hotkey);
        Form {
            hotkey,
            target_apps: remap_logic::effective_target_apps(&settings.remap.target_apps),
            ime_enabled: settings.ime_indicator.enabled,
            ime: Params::from_settings(&settings.ime_indicator),
            startup,
            check_update: settings.update.check_on_startup,
            update_every_hours: settings.update.check_every_hours,
            update_mode: UpdateMode::from_setting(&settings.update.mode),
            log: settings.log.enabled,
            history: settings.clipboard_history.clone(),
        }
    }
}

/// 画面のスレッドが持つ状態。
struct Context {
    tx: Sender<TrayMessage>,
    /// 開いたときの設定。保存時はこれに編集した項目を重ねてメインスレッドへ渡す。
    settings: Settings,
    font: HFONT,
    /// 開いたとき（最後に保存・適用したとき）の、欄の中身の控え。
    baseline: String,
    /// 「アプリ別の入力モード」の一覧（画面の一覧と同じ順）。
    app_modes: Vec<AppModeRule>,
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// 開いている設定画面。
static WINDOW: SingleWindow = SingleWindow::new();

/// 履歴の一覧を出すキー割り当てがあるか（あれば、履歴のチェックが OFF でも記録する）。
static HISTORY_ASSIGNED: AtomicBool = AtomicBool::new(false);

/// 履歴の一覧を出すキー割り当てがあるかを伝える（キー割り当てを使い始めるたびに呼ぶ）。画面を
/// 開いている間に変わったら、使える欄を合わせ直す。
pub fn set_history_assigned(assigned: bool) {
    if HISTORY_ASSIGNED.swap(assigned, Ordering::SeqCst) != assigned {
        WINDOW.post(WM_APP_HISTORY_ASSIGNED);
    }
}

/// 画面が開いているか（尋ねずに更新するとき、編集中に再起動しないように確かめる）。
pub fn is_open() -> bool {
    WINDOW.is_open()
}

/// 設定画面を開く。すでに開いていれば手前に出す。
///
/// `settings` は現在の設定（トレイで切り替えた入力モード表示の ON/OFF も反映済みのもの）、
/// `startup` は現在の自動起動の状態。
pub fn open(tx: Sender<TrayMessage>, settings: Settings, startup: bool) {
    WINDOW.open(move || unsafe { thread_main(tx, settings, startup) });
}

/// 設定画面が開いていれば閉じ（保存はしない）、スレッドが終わるのを待つ。アプリの終了時に呼ぶ。
pub fn close() {
    WINDOW.close();
}

unsafe fn thread_main(tx: Sender<TrayMessage>, settings: Settings, startup: bool) {
    ui::init_common_controls();
    let title = format!("設定 - アタイの貼り付け v{}", env!("CARGO_PKG_VERSION"));
    let Some(hwnd) = ui::create_top_window(w!("AtaiPasteSettings"), Some(wnd_proc), &title) else {
        log::error!("設定画面を作成できませんでした");
        show_message(HWND::default(), "設定画面を開けませんでした。", MB_ICONERROR);
        return;
    };
    let dpi = ui::fit_dpi(GetDpiForWindow(hwnd), CLIENT_W, CLIENT_H);
    let font = ui::create_ui_font(dpi);
    let form = Form::from_settings(&settings, startup);
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            tx,
            settings,
            font,
            baseline: String::new(),
            app_modes: Vec::new(),
        })
    });

    let items = all_items();
    ui::create_controls(hwnd, &items, font);
    ui::add_tabs(hwnd, ID_TABS, &TAB_NAMES);
    ui::add_combo_items(hwnd, ID_KEY, KEYS.iter().map(|(name, _)| *name));
    ui::add_combo_items(hwnd, ID_POSITION, Position::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_THEME, Theme::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_BADGE, BADGE_PLACES.iter().map(|(_, name)| *name));
    ui::add_combo_items(hwnd, ID_BADGE_WHEN, BadgeWhen::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_UPDATE_MODE, UpdateMode::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_CH_TRIGGER, Trigger::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_CH_KEY, KEYS.iter().map(|(name, _)| *name));
    ui::add_combo_items(hwnd, ID_CH_POSITION, MenuPosition::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_CH_THEME, HistoryTheme::ALL.iter().map(|(_, _, name)| *name));
    ui::add_combo_items(hwnd, ID_AM_MODE, AppImeMode::ALL.iter().map(|(_, _, name)| *name));
    fill_form(hwnd, &form);
    ui::place_window(hwnd, dpi, CLIENT_W, CLIENT_H);
    ui::layout(hwnd, &items, dpi);
    ui::fit_tabs(hwnd, ID_TABS);
    show_page(hwnd, 0);
    mark_clean(hwnd);
    WINDOW.set_window(hwnd);
    // 画面を作っている間にキー割り当てが変わっていても、ここからは知らせが届く。
    update_history_fields(hwnd);

    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    ui::focus(hwnd, ID_TABS);

    ui::run_message_loop(hwnd);

    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().take() {
            let _ = DeleteObject(context.font);
        }
    });
}

/// 値を画面に入れる。
unsafe fn fill_form(hwnd: HWND, form: &Form) {
    set_checked(hwnd, ID_CTRL, form.hotkey.ctrl);
    set_checked(hwnd, ID_SHIFT, form.hotkey.shift);
    set_checked(hwnd, ID_ALT, form.hotkey.alt);
    set_checked(hwnd, ID_WIN, form.hotkey.win);
    let key_index = KEYS.iter().position(|(_, vk)| *vk == form.hotkey.vk).unwrap_or(1);
    set_combo_index(hwnd, ID_KEY, key_index);
    set_text(hwnd, ID_APPS, &remap_logic::apps_to_text(&form.target_apps));
    set_checked(hwnd, ID_IME_ENABLED, form.ime_enabled);
    let ime = &form.ime;
    let position_index = Position::ALL.iter().position(|(p, _, _)| *p == ime.position).unwrap_or(0);
    set_combo_index(hwnd, ID_POSITION, position_index);
    let theme_index = Theme::ALL.iter().position(|(t, _, _)| *t == ime.theme).unwrap_or(0);
    set_combo_index(hwnd, ID_THEME, theme_index);
    set_text(hwnd, ID_HOLD, &ime_logic::format_seconds(ime.timing.hold_ms));
    set_text(hwnd, ID_FADE, &ime_logic::format_seconds(ime.timing.fade_ms));
    set_text(hwnd, ID_SIZE, &ime.size.to_string());
    set_text(hwnd, ID_OPACITY, &ime.opacity.to_string());
    set_checked(hwnd, ID_FULLSCREEN, ime.hide_in_fullscreen);
    set_checked(hwnd, ID_NO_CAPTURE, ime.hide_from_capture);
    set_checked(hwnd, ID_FLASH, ime.flash);
    // 「出さない」が書かれていたら、出さないことにして、場所は最初のものを出しておく。
    let badge_index = BADGE_PLACES.iter().position(|(b, _)| *b == ime.badge);
    set_checked(hwnd, ID_BADGE_ENABLED, ime.badge_enabled && badge_index.is_some());
    set_combo_index(hwnd, ID_BADGE, badge_index.unwrap_or(0));
    set_text(hwnd, ID_BADGE_SIZE, &ime.badge_size.to_string());
    let when_index = BadgeWhen::ALL.iter().position(|(w, _, _)| *w == ime.badge_when).unwrap_or(0);
    set_combo_index(hwnd, ID_BADGE_WHEN, when_index);
    set_text(hwnd, ID_BADGE_HOLD, &ime_logic::format_seconds(ime.badge_hold_ms));
    set_text(hwnd, ID_BADGE_OPACITY, &ime.badge_opacity.to_string());
    set_checked(hwnd, ID_BADGE_IBEAM, ime.badge_on_ibeam);
    set_checked(hwnd, ID_BADGE_KEEP, ime.badge_keep_at_caret);
    set_checked(hwnd, ID_STARTUP, form.startup);
    set_checked(hwnd, ID_UPDATE, form.check_update);
    set_checked(hwnd, ID_UPDATE_PERIODIC, form.update_every_hours > 0);
    set_text(
        hwnd,
        ID_UPDATE_PERIODIC,
        &format!("起動している間も {} 時間おきに確認する(&T)", periodic_hours(form.update_every_hours)),
    );
    let mode_index = UpdateMode::ALL.iter().position(|(m, _, _)| *m == form.update_mode).unwrap_or(0);
    set_combo_index(hwnd, ID_UPDATE_MODE, mode_index);
    update_update_fields(hwnd);
    set_checked(hwnd, ID_LOG, form.log);
    fill_history(hwnd, &form.history);
    update_ime_fields(hwnd);
    set_checked(hwnd, ID_AM_ENABLED, ime.app_modes_enabled);
    set_app_modes(hwnd, ime.app_modes.clone(), None);
    set_text(hwnd, ID_AM_APP, "");
    set_combo_index(hwnd, ID_AM_MODE, 0);
    update_app_mode_fields(hwnd);
}

/// 「アプリ別の入力モード」の一覧を置き換え、画面の一覧に出す。`select` は選んでおく行。
unsafe fn set_app_modes(hwnd: HWND, rules: Vec<AppModeRule>, select: Option<usize>) {
    let labels: Vec<String> = rules.iter().map(AppModeRule::label).collect();
    ui::set_list_items(hwnd, ID_AM_LIST, &labels, select);
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().as_mut() {
            context.app_modes = rules;
        }
    });
}

/// 「アプリ別の入力モード」の一覧（画面に出しているもの）。
fn app_modes() -> Vec<AppModeRule> {
    CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.app_modes.clone()).unwrap_or_default())
}

/// アプリ別の入力モードを使わないときは、一覧と入力の欄を使えなくする。「削除」は、一覧の行を
/// 選んでいるときだけ使える。
unsafe fn update_app_mode_fields(hwnd: HWND) {
    let on = is_checked(hwnd, ID_AM_ENABLED);
    for id in [ID_AM_LIST, ID_AM_APP, ID_AM_PICK, ID_AM_MODE, ID_AM_ADD] {
        set_field_enabled(hwnd, id, on);
    }
    ui::set_enabled(hwnd, ID_AM_REMOVE, on && ui::list_index(hwnd, ID_AM_LIST).is_some());
}

/// 一覧で選んでいるアプリと入力モードを、下の欄に入れる。選んでいなければアプリの欄を空にする。
unsafe fn fill_app_mode_inputs(hwnd: HWND) {
    let rule = ui::list_index(hwnd, ID_AM_LIST).and_then(|i| app_modes().get(i).cloned());
    let Some(rule) = rule else {
        set_text(hwnd, ID_AM_APP, "");
        return;
    };
    set_text(hwnd, ID_AM_APP, &rule.app);
    let mode_index = AppImeMode::ALL.iter().position(|(m, _, _)| *m == rule.mode).unwrap_or(0);
    set_combo_index(hwnd, ID_AM_MODE, mode_index);
}

/// 更新をどちらも確認しないときは、見つかったときの動きを選べなくする。
unsafe fn update_update_fields(hwnd: HWND) {
    let on = is_checked(hwnd, ID_UPDATE) || is_checked(hwnd, ID_UPDATE_PERIODIC);
    set_field_enabled(hwnd, ID_UPDATE_MODE, on);
}

/// 「アプリ別の入力モード」の欄（アプリか入力モード）に入力しているところか。
unsafe fn editing_app_mode(hwnd: HWND) -> bool {
    let focus = GetFocus();
    [ID_AM_APP, ID_AM_MODE]
        .iter()
        .any(|&id| GetDlgItem(hwnd, id).is_ok_and(|control| control == focus))
}

/// 「追加」: 入力したアプリを、選んだ入力モードで一覧に足す（すでにあれば入力モードを置き換える）。
unsafe fn on_add_app_mode(hwnd: HWND) {
    let mode = selected_app_mode(hwnd);
    let mut rules = app_modes();
    let Some(index) = ime_logic::add_app_mode_rule(&mut rules, &get_text(hwnd, ID_AM_APP), mode) else {
        report_invalid(hwnd, ID_AM_APP, "アプリの実行ファイル名を入力してください（例: EXCEL.EXE）。");
        return;
    };
    set_app_modes(hwnd, rules, Some(index));
    set_text(hwnd, ID_AM_APP, "");
    update_app_mode_fields(hwnd);
    ui::focus(hwnd, ID_AM_APP);
}

/// 「削除」: 一覧で選んでいるアプリを消す。
unsafe fn on_remove_app_mode(hwnd: HWND) {
    let mut rules = app_modes();
    let Some(index) = ui::list_index(hwnd, ID_AM_LIST).filter(|&i| i < rules.len()) else {
        show_message(hwnd, "削除するアプリを、一覧で選んでください。", MB_ICONINFORMATION);
        return;
    };
    rules.remove(index);
    let select = (!rules.is_empty()).then(|| index.min(rules.len() - 1));
    set_app_modes(hwnd, rules, select);
    // 消したアプリが欄に残っていると「まだ追加していない」ことになるので、欄も合わせる。
    fill_app_mode_inputs(hwnd);
    ui::focus(hwnd, ID_AM_LIST);
    update_app_mode_fields(hwnd);
}

/// 「アプリ別の入力モード」で選んでいる入力モード。
unsafe fn selected_app_mode(hwnd: HWND) -> AppImeMode {
    combo_index(hwnd, ID_AM_MODE)
        .and_then(|i| AppImeMode::ALL.get(i))
        .map_or(AppImeMode::Japanese, |(m, _, _)| *m)
}

/// 「アプリ別の入力モード」の欄に入れたまま、まだ「追加」していないアプリがあれば、その説明を返す
/// （「追加」を押し忘れたまま保存して、効かないと思われないように）。
unsafe fn app_mode_not_added(hwnd: HWND) -> Option<String> {
    if !field_enabled(hwnd, ID_AM_APP) {
        return None;
    }
    let app = remap_logic::normalize_app(&get_text(hwnd, ID_AM_APP))?;
    let mode = selected_app_mode(hwnd);
    match app_modes().iter().find(|r| r.app == app) {
        Some(rule) if rule.mode == mode => None,
        Some(_) => Some(format!(
            "「{app}」の入力モードの変更は、まだ一覧に入っていません。「追加」を押すか、欄を空にしてください。"
        )),
        None => Some(format!(
            "「{app}」はまだ一覧に入っていません。「追加」を押すか、欄を空にしてください。"
        )),
    }
}

/// 欄の中身の控え（保存していない変更があるかを調べるのに使う）。「アプリ別の入力モード」の一覧も含め、
/// 一覧に足す前の入力欄と、別のタブのチェックの写しは含めない。
unsafe fn form_snapshot(hwnd: HWND) -> String {
    let items: Vec<Item> = all_items()
        .into_iter()
        .filter(|item| {
            ![ID_AM_APP, ID_AM_MODE, ID_BADGE_PARENT, ID_CH_PARENT].contains(&item.id)
        })
        .collect();
    let rules: Vec<String> = app_modes().iter().map(AppModeRule::label).collect();
    format!("{}\u{1f}{}", ui::snapshot(hwnd, &items), rules.join("\u{1e}"))
}

/// 入力モードの表示を使わないときは、表示のしかたの欄を使えなくする。チェックの写しも合わせる。
unsafe fn update_ime_fields(hwnd: HWND) {
    let on = is_checked(hwnd, ID_IME_ENABLED);
    set_checked(hwnd, ID_BADGE_PARENT, on);
    let flash = on && is_checked(hwnd, ID_FLASH);
    for id in [ID_POSITION, ID_THEME, ID_HOLD, ID_FADE, ID_SIZE, ID_OPACITY, ID_PREVIEW] {
        set_field_enabled(hwnd, id, flash);
    }
    for id in [ID_FLASH, ID_FULLSCREEN, ID_NO_CAPTURE, ID_BADGE_ENABLED] {
        set_field_enabled(hwnd, id, on);
    }
    // 小さな印の出し方は、小さな印を出すときだけ使う。
    let on = on && is_checked(hwnd, ID_BADGE_ENABLED);
    for id in [ID_BADGE, ID_BADGE_SIZE, ID_BADGE_WHEN, ID_BADGE_OPACITY] {
        set_field_enabled(hwnd, id, on);
    }
    // 出しておく時間は「出し続ける」以外で、マウスカーソルの形は「おまかせ」のときに使う。
    let when = combo_index(hwnd, ID_BADGE_WHEN)
        .and_then(|i| BadgeWhen::ALL.get(i))
        .map_or(BadgeWhen::Auto, |(w, _, _)| *w);
    set_field_enabled(hwnd, ID_BADGE_HOLD, on && when != BadgeWhen::Always);
    set_field_enabled(hwnd, ID_BADGE_IBEAM, on && when == BadgeWhen::Auto);
    set_field_enabled(hwnd, ID_BADGE_KEEP, on && when == BadgeWhen::Auto);
}

/// 今の欄の中身を「保存済みの状態」として覚える。
unsafe fn mark_clean(hwnd: HWND) {
    let snapshot = form_snapshot(hwnd);
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().as_mut() {
            context.baseline = snapshot;
        }
    });
    update_apply_button(hwnd);
}

/// 保存していない変更があるか。「アプリ別の入力モード」の欄に入れたまま、まだ追加していないアプリも
/// 変更とみなす（閉じるときに黙って捨てないように）。
unsafe fn is_changed(hwnd: HWND) -> bool {
    let baseline = CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.baseline.clone()));
    baseline.is_some_and(|baseline| baseline != form_snapshot(hwnd))
        || app_mode_not_added(hwnd).is_some()
}

/// 「適用」を、保存していない変更があるときだけ使えるようにする。
unsafe fn update_apply_button(hwnd: HWND) {
    let changed = is_changed(hwnd);
    // 使えなくするボタンにいると、キーボードで操作できなくなるので「OK」へ移る。
    if !changed && GetDlgItem(hwnd, ID_APPLY).is_ok_and(|control| control == GetFocus()) {
        ui::focus(hwnd, ID_SAVE);
    }
    ui::set_enabled(hwnd, ID_APPLY, changed);
}

/// 「キャンセル」・閉じるボタン・Esc: 保存していない変更があれば、保存するか確かめてから閉じる。
unsafe fn on_close(hwnd: HWND) {
    if is_changed(hwnd) {
        let choice = ui::ask_choice(
            hwnd,
            "保存していない変更があります。",
            &["保存して閉じる", "保存せずに閉じる", "戻る"],
            0,
        );
        // 尋ねている間に、アプリの終了で閉じられていることがある。
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        match choice {
            Some(0) => {
                on_save(hwnd, true);
                return;
            }
            Some(1) => {}
            _ => return,
        }
    }
    let _ = DestroyWindow(hwnd);
}

/// クリップボードの履歴の設定を画面に入れる。
unsafe fn fill_history(hwnd: HWND, settings: &ClipboardHistorySettings) {
    let config = clip_history::Config::from_settings(settings);
    set_checked(hwnd, ID_CH_ENABLED, config.enabled);
    let trigger_index = Trigger::ALL.iter().position(|(t, _, _)| *t == config.trigger).unwrap_or(0);
    set_combo_index(hwnd, ID_CH_TRIGGER, trigger_index);
    // 一覧を出す操作がキーの組み合わせでないときも、保存してあるキーをそのまま出す（出さないと、
    // 次に保存したときに既定のキーで上書きしてしまう）。読めないキーなら、既定のキーを出す。
    let hotkey = clip_history::parse_hotkey(&settings.hotkey)
        .ok()
        .or_else(|| Hotkey::parse(&ClipboardHistorySettings::default().hotkey).ok())
        .unwrap_or_default();
    set_checked(hwnd, ID_CH_CTRL, hotkey.ctrl);
    set_checked(hwnd, ID_CH_SHIFT, hotkey.shift);
    set_checked(hwnd, ID_CH_ALT, hotkey.alt);
    set_checked(hwnd, ID_CH_WIN, hotkey.win);
    let key_index = KEYS.iter().position(|(_, vk)| *vk == hotkey.vk).unwrap_or(0);
    set_combo_index(hwnd, ID_CH_KEY, key_index);
    set_text(hwnd, ID_CH_INTERVAL, &ime_logic::format_seconds(u64::from(config.double_tap_ms)));
    set_text(hwnd, ID_CH_MAX, &config.max_items.to_string());
    let position_index = MenuPosition::ALL
        .iter()
        .position(|(p, _, _)| *p == config.position)
        .unwrap_or(0);
    set_combo_index(hwnd, ID_CH_POSITION, position_index);
    set_checked(hwnd, ID_CH_KEEP, config.keep_after_exit);
    set_text(hwnd, ID_CH_WIDTH, &config.width.to_string());
    set_text(hwnd, ID_CH_OPACITY, &config.opacity.to_string());
    set_text(hwnd, ID_CH_PAGE, &config.page_size.to_string());
    set_checked(hwnd, ID_CH_MOVE_TOP, config.move_to_top);
    set_checked(hwnd, ID_CH_IMAGES, config.record_images);
    set_checked(hwnd, ID_CH_KEEP_OPEN, config.keep_open);
    set_text(hwnd, ID_CH_EXCLUDE, &remap_logic::apps_to_text(&config.exclude_apps));
    let theme_index = HistoryTheme::ALL.iter().position(|(t, _, _)| *t == config.theme).unwrap_or(0);
    set_combo_index(hwnd, ID_CH_THEME, theme_index);
    update_history_fields(hwnd);
}

/// 履歴の欄を使える・使えないにし、チェックの写しと説明を合わせる。
///
/// 一覧を出す操作の欄は、履歴のチェックが ON のときだけ使う。ほかの欄は、キー割り当てだけで
/// 記録しているときも使う（`main.rs` の `configure_hotkeys`）。
unsafe fn update_history_fields(hwnd: HWND) {
    let on = is_checked(hwnd, ID_CH_ENABLED);
    let assigned = HISTORY_ASSIGNED.load(Ordering::SeqCst);
    set_checked(hwnd, ID_CH_PARENT, on);
    set_text(hwnd, ID_CH_NOTE, history_note(on, assigned, false));
    set_text(hwnd, ID_CH_PARENT_NOTE, history_note(on, assigned, true));
    let trigger = combo_index(hwnd, ID_CH_TRIGGER)
        .and_then(|i| Trigger::ALL.get(i))
        .map_or(Trigger::Hotkey, |(t, _, _)| *t);
    let uses_key = trigger == Trigger::Hotkey;
    // キーの欄と間隔の欄は同じ行にあり、出す操作に合わせて片方だけを見せる
    // （このページを出しているときだけ）。
    let visible = page_of(ID_CH_TRIGGER) == Some(ui::tab_index(hwnd, ID_TABS));
    for id in [ID_CH_KEY_LABEL, ID_CH_CTRL, ID_CH_SHIFT, ID_CH_ALT, ID_CH_WIN, ID_CH_PLUS, ID_CH_KEY] {
        ui::set_visible(hwnd, id, visible && uses_key);
        ui::set_enabled(hwnd, id, on);
    }
    for id in [ID_CH_INTERVAL_LABEL, ID_CH_INTERVAL, ID_CH_INTERVAL_UNIT] {
        ui::set_visible(hwnd, id, visible && !uses_key);
        ui::set_enabled(hwnd, id, on);
    }
    set_field_enabled(hwnd, ID_CH_TRIGGER, on);
    for id in [
        ID_CH_MAX,
        ID_CH_POSITION,
        ID_CH_KEEP,
        ID_CH_WIDTH,
        ID_CH_OPACITY,
        ID_CH_PAGE,
        ID_CH_THEME,
        ID_CH_MOVE_TOP,
        ID_CH_IMAGES,
        ID_CH_KEEP_OPEN,
        ID_CH_EXCLUDE,
        ID_CH_PICK_EXCLUDE,
    ] {
        set_field_enabled(hwnd, id, on || assigned);
    }
    // 使えなくした欄にいると、キーボードで操作できなくなるのでタブへ移る。
    let focus = GetFocus();
    if page_of(GetDlgCtrlID(focus)).is_some() && !IsWindowEnabled(focus).as_bool() {
        ui::focus(hwnd, ID_TABS);
    }
}

/// クリップボードの履歴の設定を読み、検証する。誤りは `errors` に足す。
///
/// 使えない欄（履歴を使わず、キー割り当てでも記録していないときなど）は検証で止めず、読めない値の
/// ときだけ、保存してある値を残す。
unsafe fn read_history(hwnd: HWND, errors: &mut Vec<InputError>) -> ClipboardHistorySettings {
    let stored = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|context| context.settings.clipboard_history.clone())
            .unwrap_or_default()
    });
    let enabled = is_checked(hwnd, ID_CH_ENABLED);
    let trigger = combo_index(hwnd, ID_CH_TRIGGER)
        .and_then(|i| Trigger::ALL.get(i))
        .map_or(Trigger::Hotkey, |(t, _, _)| *t);
    let vk = combo_index(hwnd, ID_CH_KEY)
        .and_then(|i| KEYS.get(i))
        .map(|(_, vk)| *vk)
        .unwrap_or(0);
    let hotkey = Hotkey {
        ctrl: is_checked(hwnd, ID_CH_CTRL),
        shift: is_checked(hwnd, ID_CH_SHIFT),
        alt: is_checked(hwnd, ID_CH_ALT),
        win: is_checked(hwnd, ID_CH_WIN),
        vk,
    };
    // キーの欄と間隔の欄は、一覧を出す操作に合わせて片方だけを使う。
    let hotkey = value_or_saved(
        enabled && trigger == Trigger::Hotkey,
        stored.hotkey.clone(),
        hotkey
            .validate_trigger()
            .map(|_| hotkey.format())
            .map_err(|e| (ID_CH_KEY, format!("一覧を出すキー: {e}"))),
    );
    let hotkey = collect(errors, hotkey, stored.hotkey);
    let interval = value_or_saved(
        enabled && trigger != Trigger::Hotkey,
        u64::from(stored.double_tap_ms),
        ime_logic::parse_seconds(
            &get_text(hwnd, ID_CH_INTERVAL),
            u64::from(clip_history::DOUBLE_TAP_MS_MIN),
            u64::from(clip_history::DOUBLE_TAP_MS_MAX),
        )
        .ok_or_else(|| {
            (
                ID_CH_INTERVAL,
                "2 回押しの間隔は 0.2〜1 秒の数で入力してください（例: 0.4）。".to_string(),
            )
        }),
    );
    let interval = collect(errors, interval, u64::from(stored.double_tap_ms));
    let mut number = |id: i32, saved: u64, min: u64, max: u64, name: &str, unit: &str| {
        let value = read_field(hwnd, id, saved, || {
            parse_in_range(&get_text(hwnd, id), min, max)
                .ok_or_else(|| (id, format!("{name}は {min}〜{max} の数で入力してください（{unit}）。")))
        });
        collect(errors, value, saved)
    };
    let max_items = number(
        ID_CH_MAX,
        stored.max_items as u64,
        clip_history::MIN_ITEMS as u64,
        clip_history::MAX_ITEMS_LIMIT as u64,
        "残す件数",
        "件",
    ) as usize;
    let width = number(
        ID_CH_WIDTH,
        u64::from(stored.width),
        u64::from(clip_history::MIN_WIDTH),
        u64::from(clip_history::MAX_WIDTH),
        "一覧の幅",
        "px",
    ) as u32;
    let opacity = number(
        ID_CH_OPACITY,
        u64::from(stored.opacity),
        u64::from(clip_history::MIN_OPACITY),
        u64::from(clip_history::MAX_OPACITY),
        "一覧の不透明度",
        "%",
    ) as u32;
    let page_size = number(
        ID_CH_PAGE,
        stored.page_size as u64,
        clip_history::MIN_PAGE_SIZE as u64,
        clip_history::MAX_PAGE_SIZE as u64,
        "1 ページの件数",
        "件",
    ) as usize;
    let position = combo_index(hwnd, ID_CH_POSITION)
        .and_then(|i| MenuPosition::ALL.get(i))
        .map_or(MenuPosition::Caret, |(p, _, _)| *p);
    ClipboardHistorySettings {
        enabled,
        trigger: trigger.as_setting().to_string(),
        hotkey,
        double_tap_ms: interval as u32,
        max_items,
        keep_after_exit: is_checked(hwnd, ID_CH_KEEP),
        position: position.as_setting().to_string(),
        width,
        opacity,
        page_size,
        theme: combo_index(hwnd, ID_CH_THEME)
            .and_then(|i| HistoryTheme::ALL.get(i))
            .map_or("system", |(t, _, _)| t.as_setting())
            .to_string(),
        move_to_top: is_checked(hwnd, ID_CH_MOVE_TOP),
        record_images: is_checked(hwnd, ID_CH_IMAGES),
        keep_open: is_checked(hwnd, ID_CH_KEEP_OPEN),
        exclude_apps: remap_logic::normalize_apps([get_text(hwnd, ID_CH_EXCLUDE).as_str()]),
    }
}

/// 画面の値を読み、検証する。誤りがあれば、すべて返す。
///
/// `hotkeys` は今のキー割り当て（値貼り付けのキーや、履歴の一覧を出すキーと重ならないか確かめる）。
unsafe fn read_form(
    hwnd: HWND,
    hotkeys: &[config::HotkeyRuleSetting],
) -> Result<Form, Vec<InputError>> {
    let mut errors = Vec::new();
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
    let hotkey_ok = hotkey.validate().map_err(|e| errors.push((ID_KEY, e))).is_ok();

    let target_apps = remap_logic::normalize_apps([get_text(hwnd, ID_APPS).as_str()]);
    if target_apps.is_empty() {
        errors.push((ID_APPS, "対象アプリを 1 つ以上入力してください（例: EXCEL.EXE）。".into()));
    }

    let ime = read_ime_params(hwnd, &mut errors);
    let history = read_history(hwnd, &mut errors);
    if let Some(message) = app_mode_not_added(hwnd) {
        errors.push((ID_AM_APP, message));
    }
    // 値貼り付けのキーが、キー割り当てと重なっていないか確かめる（値貼り付けが先に効くので、
    // 重なった割り当ては使われなくなる）。
    if hotkey_ok {
        // 対象アプリが空だと、すべてのアプリと重なることになってしまうので、書いてから確かめる。
        if !target_apps.is_empty() {
            if let Some(message) = hotkey_rules::find_conflict(hotkeys, (hotkey, &target_apps)) {
                errors.push((ID_KEY, message));
            }
        }
        if !errors.iter().any(|(id, _)| *id == ID_CH_KEY) {
            if let Some(message) = history_conflict(hotkey, &history, hotkeys) {
                errors.push((ID_CH_KEY, message));
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(Form {
        hotkey,
        target_apps,
        ime_enabled: is_checked(hwnd, ID_IME_ENABLED),
        ime,
        startup: is_checked(hwnd, ID_STARTUP),
        check_update: is_checked(hwnd, ID_UPDATE),
        update_every_hours: if is_checked(hwnd, ID_UPDATE_PERIODIC) {
            let saved = CONTEXT.with(|c| {
                c.borrow().as_ref().map_or(0, |context| context.settings.update.check_every_hours)
            });
            periodic_hours(saved)
        } else {
            0
        },
        update_mode: combo_index(hwnd, ID_UPDATE_MODE)
            .and_then(|i| UpdateMode::ALL.get(i))
            .map_or(UpdateMode::Ask, |(m, _, _)| *m),
        log: is_checked(hwnd, ID_LOG),
        history,
    })
}

/// 欄が使える（灰色になっていない）か。
unsafe fn field_enabled(hwnd: HWND, id: i32) -> bool {
    GetDlgItem(hwnd, id).is_ok_and(|control| IsWindowEnabled(control).as_bool())
}

/// 欄の値を読む。使えない（灰色の）欄は、誤りがあっても止めない（[`value_or_saved`]）。
unsafe fn read_field<T>(
    hwnd: HWND,
    id: i32,
    saved: T,
    read: impl FnOnce() -> Result<T, InputError>,
) -> Result<T, InputError> {
    value_or_saved(field_enabled(hwnd, id), saved, read())
}

/// 入力モード表示の出し方（位置・色・時間・大きさ・不透明度・全画面）を読む。誤りは `errors` に足す。
unsafe fn read_ime_params(hwnd: HWND, errors: &mut Vec<InputError>) -> Params {
    let saved = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|context| context.settings.ime_indicator.clone())
            .unwrap_or_default()
    });
    let timing = read_timing(hwnd, &saved, errors);
    let size = read_field(hwnd, ID_SIZE, saved.size, || read_size(hwnd));
    let size = collect(errors, size, saved.size);
    let opacity = read_field(hwnd, ID_OPACITY, saved.opacity, || {
        parse_in_range(
            &get_text(hwnd, ID_OPACITY),
            u64::from(OPACITY_MIN),
            u64::from(OPACITY_MAX),
        )
        .map(|v| v as u32)
        .ok_or_else(|| {
            (
                ID_OPACITY,
                format!("大きな表示の不透明度は {OPACITY_MIN}〜{OPACITY_MAX} の数で入力してください。"),
            )
        })
    });
    let opacity = collect(errors, opacity, saved.opacity);
    let position = combo_index(hwnd, ID_POSITION)
        .and_then(|i| Position::ALL.get(i))
        .map(|(p, _, _)| *p)
        .unwrap_or(Position::Center);
    let theme = combo_index(hwnd, ID_THEME)
        .and_then(|i| Theme::ALL.get(i))
        .map(|(t, _, _)| *t)
        .unwrap_or(Theme::Dark);
    let badge_size = read_field(hwnd, ID_BADGE_SIZE, saved.badge_size, || {
        parse_in_range(
            &get_text(hwnd, ID_BADGE_SIZE),
            u64::from(ime_logic::BADGE_SIZE_MIN),
            u64::from(ime_logic::BADGE_SIZE_MAX),
        )
        .map(|v| v as u32)
        .ok_or_else(|| {
            (
                ID_BADGE_SIZE,
                format!(
                    "小さな印の大きさは {}〜{} の数で入力してください。",
                    ime_logic::BADGE_SIZE_MIN,
                    ime_logic::BADGE_SIZE_MAX
                ),
            )
        })
    });
    let badge_size = collect(errors, badge_size, saved.badge_size);
    let badge_hold_ms = read_field(hwnd, ID_BADGE_HOLD, saved.badge_hold_ms, || {
        ime_logic::parse_seconds(
            &get_text(hwnd, ID_BADGE_HOLD),
            ime_logic::BADGE_HOLD_MS_MIN,
            ime_logic::BADGE_HOLD_MS_MAX,
        )
        .ok_or_else(|| {
            (
                ID_BADGE_HOLD,
                format!(
                    "小さな印の表示時間は {}〜{} 秒で入力してください。",
                    ime_logic::format_seconds(ime_logic::BADGE_HOLD_MS_MIN),
                    ime_logic::format_seconds(ime_logic::BADGE_HOLD_MS_MAX)
                ),
            )
        })
    });
    let badge_hold_ms = collect(errors, badge_hold_ms, saved.badge_hold_ms);
    let badge_opacity = read_field(hwnd, ID_BADGE_OPACITY, saved.badge_opacity, || {
        parse_in_range(
            &get_text(hwnd, ID_BADGE_OPACITY),
            u64::from(ime_logic::BADGE_OPACITY_MIN),
            u64::from(ime_logic::BADGE_OPACITY_MAX),
        )
        .map(|v| v as u32)
        .ok_or_else(|| {
            (
                ID_BADGE_OPACITY,
                format!(
                    "小さな印の不透明度は {}〜{} の数で入力してください。",
                    ime_logic::BADGE_OPACITY_MIN,
                    ime_logic::BADGE_OPACITY_MAX
                ),
            )
        })
    });
    let badge_opacity = collect(errors, badge_opacity, saved.badge_opacity);
    Params {
        timing,
        size,
        position,
        theme,
        opacity,
        hide_in_fullscreen: is_checked(hwnd, ID_FULLSCREEN),
        hide_from_capture: is_checked(hwnd, ID_NO_CAPTURE),
        flash: is_checked(hwnd, ID_FLASH),
        badge_enabled: is_checked(hwnd, ID_BADGE_ENABLED),
        badge: combo_index(hwnd, ID_BADGE)
            .and_then(|i| BADGE_PLACES.get(i))
            .map_or(Badge::Caret, |(b, _)| *b),
        badge_size,
        badge_when: combo_index(hwnd, ID_BADGE_WHEN)
            .and_then(|i| BadgeWhen::ALL.get(i))
            .map_or(BadgeWhen::Auto, |(w, _, _)| *w),
        badge_on_ibeam: is_checked(hwnd, ID_BADGE_IBEAM),
        badge_keep_at_caret: is_checked(hwnd, ID_BADGE_KEEP),
        badge_hold_ms,
        badge_opacity,
        app_modes_enabled: is_checked(hwnd, ID_AM_ENABLED),
        app_modes: app_modes(),
    }
}

/// 表示時間とフェードアウトの時間（秒で入力）を読む。使えない欄は、保存してある値を使う。
unsafe fn read_timing(
    hwnd: HWND,
    saved: &ImeIndicatorSettings,
    errors: &mut Vec<InputError>,
) -> Timing {
    let hold_ms = read_field(hwnd, ID_HOLD, saved.hold_ms, || {
        ime_logic::parse_seconds(&get_text(hwnd, ID_HOLD), HOLD_MS_MIN, HOLD_MS_MAX).ok_or_else(
            || {
                (
                    ID_HOLD,
                    format!(
                        "表示時間は {}〜{} 秒の数で入力してください（例: 0.4、1.5）。",
                        ime_logic::format_seconds(HOLD_MS_MIN),
                        ime_logic::format_seconds(HOLD_MS_MAX)
                    ),
                )
            },
        )
    });
    let hold_ms = collect(errors, hold_ms, saved.hold_ms);
    let fade_ms = read_field(hwnd, ID_FADE, saved.fade_ms, || {
        ime_logic::parse_seconds(&get_text(hwnd, ID_FADE), FADE_MS_MIN, FADE_MS_MAX).ok_or_else(
            || {
                (
                    ID_FADE,
                    format!(
                        "フェードアウトは {}〜{} 秒の数で入力してください（例: 0.25）。",
                        ime_logic::format_seconds(FADE_MS_MIN),
                        ime_logic::format_seconds(FADE_MS_MAX)
                    ),
                )
            },
        )
    });
    let fade_ms = collect(errors, fade_ms, saved.fade_ms);
    Timing { hold_ms, fade_ms }
}

/// 表示の大きさを読む。
unsafe fn read_size(hwnd: HWND) -> Result<u32, InputError> {
    parse_in_range(&get_text(hwnd, ID_SIZE), u64::from(SIZE_MIN), u64::from(SIZE_MAX))
        .map(|v| v as u32)
        .ok_or_else(|| {
            (
                ID_SIZE,
                format!("大きな表示の大きさは {SIZE_MIN}〜{SIZE_MAX} の数で入力してください。"),
            )
        })
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            // 別のタブのチェックの写しは、押されたら元のチェックに写す（使える欄は下で合わせる）。
            if id == ID_BADGE_PARENT && code == BN_CLICKED {
                set_checked(hwnd, ID_IME_ENABLED, is_checked(hwnd, ID_BADGE_PARENT));
            }
            if id == ID_CH_PARENT && code == BN_CLICKED {
                set_checked(hwnd, ID_CH_ENABLED, is_checked(hwnd, ID_CH_PARENT));
            }
            if (id == ID_CH_TRIGGER && (code == CBN_SELCHANGE || code == CBN_CLOSEUP))
                || ((id == ID_CH_ENABLED || id == ID_CH_PARENT) && code == BN_CLICKED)
            {
                update_history_fields(hwnd);
            }
            if id == ID_BADGE_WHEN && (code == CBN_SELCHANGE || code == CBN_CLOSEUP) {
                update_ime_fields(hwnd);
            }
            if [ID_IME_ENABLED, ID_BADGE_PARENT, ID_FLASH, ID_BADGE_ENABLED].contains(&id)
                && code == BN_CLICKED
            {
                update_ime_fields(hwnd);
            }
            if id == ID_AM_ENABLED && code == BN_CLICKED {
                update_app_mode_fields(hwnd);
            }
            if id == ID_AM_LIST && code == LBN_SELCHANGE {
                fill_app_mode_inputs(hwnd);
                update_app_mode_fields(hwnd);
            }
            if (id == ID_UPDATE || id == ID_UPDATE_PERIODIC) && code == BN_CLICKED {
                update_update_fields(hwnd);
            }
            if code == BN_CLICKED {
                match id {
                    // Enter は「OK」として届く。アプリを入力しているところなら「追加」にする。
                    // 欄に足していないアプリがあるときだけ「追加」にする（空なら「OK」のまま）。
                    ID_SAVE if editing_app_mode(hwnd) && app_mode_not_added(hwnd).is_some() => {
                        on_add_app_mode(hwnd)
                    }
                    ID_SAVE | ID_APPLY => {
                        on_save(hwnd, id == ID_SAVE);
                    }
                    ID_CANCEL => on_close(hwnd),
                    ID_PREVIEW => on_preview(hwnd),
                    ID_DEFAULTS => on_defaults(hwnd),
                    ID_OPEN_FOLDER => on_open_folder(hwnd),
                    ID_OPEN_LOG => on_open_log(hwnd),
                    ID_CH_CLEAR => on_clear_history(hwnd),
                    ID_EXPORT => on_export(hwnd),
                    ID_IMPORT => on_import(hwnd),
                    ID_PICK_APP => on_pick_app(hwnd, ID_APPS),
                    ID_CH_PICK_EXCLUDE => on_pick_app(hwnd, ID_CH_EXCLUDE),
                    ID_AM_PICK => on_pick_app(hwnd, ID_AM_APP),
                    ID_AM_ADD => on_add_app_mode(hwnd),
                    ID_AM_REMOVE => on_remove_app_mode(hwnd),
                    ID_HELP => on_help(),
                    _ => {}
                }
            }
            // CBN_SELCHANGE と LBN_SELCHANGE は同じ値。
            if matches!(code, BN_CLICKED | CBN_SELCHANGE | CBN_CLOSEUP | EN_CHANGE)
                && IsWindow(hwnd).as_bool()
            {
                update_apply_button(hwnd);
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            let header = &*(lparam.0 as *const NMHDR);
            if header.idFrom == ID_TABS as usize && header.code == ui::TCN_SELCHANGE {
                show_page(hwnd, ui::tab_index(hwnd, ID_TABS));
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            on_close(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // 別の DPI のモニターへ移った。勧められた大きさに合わせ、文字と配置を作り直す。
            let old = CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.font));
            let font =
                ui::on_dpi_changed(hwnd, &all_items(), wparam, lparam, old.unwrap_or_default());
            CONTEXT.with(|c| {
                if let Some(context) = c.borrow_mut().as_mut() {
                    context.font = font;
                }
            });
            ui::fit_tabs(hwnd, ID_TABS);
            LRESULT(0)
        }
        WM_APP_HISTORY_ASSIGNED => {
            update_history_fields(hwnd);
            LRESULT(0)
        }
        ui::WM_APP_FORCE_CLOSE => {
            let _ = DestroyWindow(hwnd);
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

/// 「アプリを選ぶ...」: 開いているアプリの一覧から選び、実行ファイル名を `id` の欄に足す。
unsafe fn on_pick_app(hwnd: HWND, id: i32) {
    // アプリ別の入力モードは 1 つずつ足すので、1 つだけ選ぶ。
    let names = process_picker::choose(hwnd, id != ID_AM_APP);
    if names.is_empty() || !IsWindow(hwnd).as_bool() {
        return;
    }
    if id == ID_AM_APP {
        set_text(hwnd, id, &names[0]);
        ui::focus(hwnd, ID_AM_MODE);
        return;
    }
    let mut text = get_text(hwnd, id);
    for name in &names {
        text = remap_logic::apps_to_text(&remap_logic::add_app(&text, name));
    }
    set_text(hwnd, id, &text);
    ui::focus(hwnd, id);
}

/// 「OK」「適用」: 検証して settings.json に書き、メインスレッドへ反映を頼む。`close` なら閉じる。
/// 保存できたら `true`。
unsafe fn on_save(hwnd: HWND, close: bool) -> bool {
    // キー割り当ては、この画面を開いたあとにキー割り当て画面で保存されていることもあるので、
    // settings.json から読み直す。
    let saved_now = config::Settings::load();
    let form = match read_form(hwnd, &saved_now.hotkeys) {
        Ok(form) => form,
        Err(errors) => {
            report_errors(hwnd, errors);
            return false;
        }
    };

    let Some((tx, mut settings)) = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|context| (context.tx.clone(), context.settings.clone()))
    }) else {
        return false;
    };
    // 履歴を残さない設定に変えると、保存してある履歴（ピン留めを含む）が消える。確かめる
    // （履歴のチェックが OFF でも、キー割り当てで記録していれば消え、していなくても画像が消える）。
    if settings.clipboard_history.keep_after_exit
        && !form.history.keep_after_exit
        && !ui::ask_danger(
            hwnd,
            "「アプリを終了しても履歴を残す」を OFF にすると、保存してある履歴\
             （ピン留めしたものを含む）は消えます。よろしいですか？",
        )
    {
        return false;
    }
    if !IsWindow(hwnd).as_bool() {
        return false;
    }
    settings.remap.hotkey = form.hotkey.format();
    settings.remap.target_apps = form.target_apps;
    // ON/OFF は、この画面を開いている間にトレイメニューで切り替えられていることがある。
    // この画面で変えていなければ、いま保存されている値を残す。
    settings.ime_indicator.enabled = if form.ime_enabled == settings.ime_indicator.enabled {
        saved_now.ime_indicator.enabled
    } else {
        form.ime_enabled
    };
    let ime = &form.ime;
    settings.ime_indicator.hold_ms = ime.timing.hold_ms;
    settings.ime_indicator.fade_ms = ime.timing.fade_ms;
    settings.ime_indicator.size = ime.size;
    settings.ime_indicator.position = ime.position.as_setting().to_string();
    settings.ime_indicator.theme = ime.theme.as_setting().to_string();
    settings.ime_indicator.opacity = ime.opacity;
    settings.ime_indicator.hide_in_fullscreen = ime.hide_in_fullscreen;
    settings.ime_indicator.hide_from_capture = ime.hide_from_capture;
    settings.ime_indicator.flash = ime.flash;
    settings.ime_indicator.badge_enabled = ime.badge_enabled;
    settings.ime_indicator.badge = ime.badge.as_setting().to_string();
    settings.ime_indicator.badge_size = ime.badge_size;
    settings.ime_indicator.badge_when = ime.badge_when.as_setting().to_string();
    settings.ime_indicator.badge_hold_ms = ime.badge_hold_ms;
    settings.ime_indicator.badge_opacity = ime.badge_opacity;
    settings.ime_indicator.badge_on_ibeam = ime.badge_on_ibeam;
    settings.ime_indicator.badge_keep_at_caret = ime.badge_keep_at_caret;
    settings.ime_indicator.app_modes_enabled = ime.app_modes_enabled;
    settings.ime_indicator.app_modes = ime
        .app_modes
        .iter()
        .map(|rule| AppImeModeSetting {
            app: rule.app.clone(),
            mode: rule.mode.as_setting().to_string(),
        })
        .collect();
    settings.log.enabled = form.log;
    settings.update.check_on_startup = form.check_update;
    settings.update.check_every_hours = form.update_every_hours;
    settings.update.mode = form.update_mode.as_setting().to_string();
    let history_enabled = if form.history.enabled == settings.clipboard_history.enabled {
        saved_now.clipboard_history.enabled
    } else {
        form.history.enabled
    };
    // 一覧の不透明度（Shift+ホイール）と「出したまま」（K キー・見出し）は、この画面を開いている
    // 間に一覧で変えられていることがある。この画面で変えていなければ、いま保存されている値を残す。
    let opened = clip_history::Config::from_settings(&settings.clipboard_history);
    let history_opacity = if form.history.opacity == opened.opacity {
        saved_now.clipboard_history.opacity
    } else {
        form.history.opacity
    };
    let history_keep_open = if form.history.keep_open == opened.keep_open {
        saved_now.clipboard_history.keep_open
    } else {
        form.history.keep_open
    };
    settings.clipboard_history = form.history;
    settings.clipboard_history.enabled = history_enabled;
    settings.clipboard_history.opacity = history_opacity;
    settings.clipboard_history.keep_open = history_keep_open;

    if let Err(e) = config::save_from_settings_window(&settings) {
        log::error!("設定の保存に失敗: {e}");
        show_message(hwnd, &format!("設定を保存できませんでした。\n\n{e}"), MB_ICONERROR);
        return false;
    }

    // 自動起動はスタートアップフォルダのショートカットで表しているので、変わったときだけ作り直す。
    let mut startup_error = None;
    if form.startup != startup::is_enabled() {
        let result = if form.startup {
            startup::enable()
        } else {
            startup::disable()
        };
        if let Err(e) = result {
            log::error!("自動起動設定失敗: {e}");
            startup_error = Some(e.to_string());
        }
    }

    let _ = tx.send(TrayMessage::SettingsSaved(Box::new(settings.clone())));
    log::info!("設定を保存しました");
    // 画面と違う値を残した欄（トレイメニューや一覧で変えられていたもの）は、保存した値に合わせて
    // おく。合わせないと、もう一度「適用」したときに、画面で変えたものとして書き戻してしまう。
    set_checked(hwnd, ID_IME_ENABLED, settings.ime_indicator.enabled);
    update_ime_fields(hwnd);
    let history = clip_history::Config::from_settings(&settings.clipboard_history);
    set_checked(hwnd, ID_CH_ENABLED, history.enabled);
    set_text(hwnd, ID_CH_OPACITY, &history.opacity.to_string());
    set_checked(hwnd, ID_CH_KEEP_OPEN, history.keep_open);
    update_history_fields(hwnd);
    // 「適用」のあとも続けて編集できるよう、保存した内容を今の状態として覚える。
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().as_mut() {
            context.settings = settings;
        }
    });
    mark_clean(hwnd);

    if let Some(e) = startup_error {
        show_message(
            hwnd,
            &format!("設定は保存しましたが、自動起動の設定を変えられませんでした。\n\n詳細: {e}"),
            MB_ICONWARNING,
        );
    }
    if close && IsWindow(hwnd).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
    true
}

/// 履歴の一覧を出すキーが、値貼り付けのキーやキー割り当てと重なっていれば、その説明を返す。
fn history_conflict(
    remap: Hotkey,
    history: &ClipboardHistorySettings,
    hotkeys: &[config::HotkeyRuleSetting],
) -> Option<String> {
    let history = clip_history::Config::from_settings(history);
    if !history.enabled {
        return None;
    }
    let key = history.hotkey?;
    if key == remap {
        return Some(format!(
            "クリップボードの履歴を出すキー（{}）が、値貼り付けのキーと同じです。別のキーにしてください。",
            key.format()
        ));
    }
    hotkey_rules::find_key_in_rules(hotkeys, key).map(|n| {
        format!(
            "クリップボードの履歴を出すキー（{}）は、キー割り当ての {n} 番目でも使っています。\
             別のキーにするか、キー割り当てを変えてください。",
            key.format()
        )
    })
}

/// 「ピン留め以外を削除...」: 覚えている履歴と、保存した履歴を消す（ピン留めは残す）。
unsafe fn on_clear_history(hwnd: HWND) {
    if ui::ask_danger(hwnd, "クリップボードの履歴を、ピン留めしたものを除いてすべて削除しますか？\n\n削除した履歴は元に戻せません。") {
        actions::clear_history();
        show_message(hwnd, "クリップボードの履歴を削除しました（ピン留めしたものは残しています）。", MB_ICONINFORMATION);
    }
}

/// 書き出し・読み込みで選べるファイルの種類。
const FILE_FILTER: &str = "アタイの貼り付けの設定 (*.json)\0*.json\0すべてのファイル (*.*)\0*.*\0";

/// 「設定を書き出す...」: 保存済みの設定・キー割り当て・自動起動の状態を 1 つのファイルにする。
unsafe fn on_export(hwnd: HWND) {
    let mut note = "";
    if is_changed(hwnd) {
        let choice = ui::ask_choice(
            hwnd,
            "保存していない変更があります。書き出すのは、保存してある設定だけです。",
            &["保存してから書き出す", "変更を含めずに書き出す", "戻る"],
            0,
        );
        // 尋ねている間に、アプリの終了で閉じられていることがある。
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        match choice {
            Some(0) if on_save(hwnd, false) => {}
            Some(1) => note = "\n\nこの画面でまだ保存していない変更は含まれていません。",
            _ => return,
        }
    }
    let Some(path) = ui::choose_file(hwnd, true, FILE_FILTER, "json", "アタイの貼り付けの設定.json")
    else {
        return;
    };
    let result = config::export_all(startup::is_enabled())
        .and_then(|text| std::fs::write(&path, text).map_err(|e| e.to_string()));
    match result {
        Ok(()) => {
            log::info!("設定を書き出しました（{}）", path.display());
            show_message(
                hwnd,
                &format!("設定を書き出しました。\n\n{}{note}", path.display()),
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

/// 「設定を読み込む...」: 書き出したファイルで、設定とキー割り当てを置き換えてすぐに使う。
unsafe fn on_import(hwnd: HWND) {
    let Some(path) = ui::choose_file(hwnd, false, FILE_FILTER, "json", "") else {
        return;
    };
    let read = std::fs::metadata(&path)
        .map_err(|e| e.to_string())
        .and_then(|m| {
            if m.len() > config::SETTINGS_FILE_MAX_BYTES {
                Err("ファイルが大きすぎます".to_string())
            } else {
                std::fs::read_to_string(&path).map_err(|e| e.to_string())
            }
        })
        .and_then(|text| config::parse_import(&text));
    // 書かれていないキー割り当て・定型文は今のものを残し、更新の確認先は今のままにする。
    let current = config::Settings::load();
    let read = read.and_then(|imported| config::merge_import(imported, &current));
    let imported = match read {
        Ok(imported) => imported,
        Err(e) => {
            show_message(
                hwnd,
                &format!("読み込めませんでした。\n\n{}\n{e}", path.display()),
                MB_ICONERROR,
            );
            return;
        }
    };
    let unsaved = if is_changed(hwnd) {
        "この画面でまだ保存していない変更は、捨てられます。\n\n"
    } else {
        ""
    };
    if !ui::ask_danger(
        hwnd,
        &format!(
            "今の設定を、読み込んだものに置き換えます。\n\n\
             キー割り当て: 今 {} 件 → {} 件\n\
             定型文: 今 {} 件 → {} 件\n\n\
             {unsaved}読み込んだあと、この画面は閉じます。よろしいですか？",
            current.hotkeys.len(),
            imported.settings.hotkeys.len(),
            current.snippets.len(),
            imported.settings.snippets.len()
        ),
    ) {
        return;
    }
    if let Err(e) = config::replace_settings(&imported.root) {
        log::error!("設定の読み込みに失敗: {e}");
        show_message(hwnd, &format!("設定を書き込めませんでした。\n\n{e}"), MB_ICONERROR);
        return;
    }
    let mut startup_error = None;
    if let Some(autostart) = imported.autostart {
        if autostart != startup::is_enabled() {
            let result = if autostart {
                startup::enable()
            } else {
                startup::disable()
            };
            if let Err(e) = result {
                startup_error = Some(e.to_string());
            }
        }
    }
    log::info!("設定を読み込みました（{}）", path.display());
    let Some(tx) = CONTEXT.with(|c| c.borrow().as_ref().map(|context| context.tx.clone())) else {
        return;
    };
    let _ = tx.send(TrayMessage::SettingsImported(Box::new(imported.settings.clone())));
    let mut message = "設定を読み込み、使い始めました。".to_string();
    // 読み込んだキーどうしが重なっていれば知らせる（使えない割り当てがあることになるため）。
    let settings = &imported.settings;
    let (remap, _) = Hotkey::from_setting(&settings.remap.hotkey);
    let apps = remap_logic::effective_target_apps(&settings.remap.target_apps);
    let conflict = hotkey_rules::find_conflict(&settings.hotkeys, (remap, &apps))
        .or_else(|| history_conflict(remap, &settings.clipboard_history, &settings.hotkeys));
    if let Some(conflict) = conflict {
        message.push_str(&format!("\n\n注意: {conflict}"));
    }
    if let Some(e) = startup_error {
        message.push_str(&format!("\n\nただし、自動起動の設定を変えられませんでした: {e}"));
    }
    message.push_str("\n\nこの設定画面は閉じます。続けて変えるときは、開き直してください。");
    show_message(hwnd, &message, MB_ICONINFORMATION);
    // 画面の値は読み込む前のものなので、閉じる（開き直すと読み込んだ値が出る）。
    let _ = DestroyWindow(hwnd);
}

/// 「大きな表示を試す」: 入力中の表示時間・フェードアウト・大きさで、入力モードを試しに表示する。
unsafe fn on_preview(hwnd: HWND) {
    let mut errors = Vec::new();
    let params = read_ime_params(hwnd, &mut errors);
    if !errors.is_empty() {
        report_errors(hwnd, errors);
        return;
    }
    if !ime_indicator::preview(params) {
        show_message(
            hwnd,
            "入力モード表示が動いていないため、試せません。アプリを起動し直してください。",
            MB_ICONINFORMATION,
        );
    }
}

/// 動いている間に確認する間隔（時間）。設定ファイルで決めた間隔があればそれを、
/// 無ければ（0 = 確認しない）既定の間隔を使う。
fn periodic_hours(saved: u64) -> u64 {
    if saved > 0 {
        saved
    } else {
        config::DEFAULT_CHECK_EVERY_HOURS
    }
}

/// 「すべて既定値に戻す」: 確かめてから、画面の値を既定値にする（保存するまでは反映しない）。
/// 自動起動は既定値を持たない（ショートカットの有無で決まる）ので、今の選択のままにする。
unsafe fn on_defaults(hwnd: HWND) {
    if !ui::ask_danger(
        hwnd,
        "すべてのタブの設定を、既定値に戻しますか？\n\n\
         次の一覧に書いた内容も無くなります。\n\
         ・値貼り付けの対象アプリ（EXCEL.EXE だけになります）\n\
         ・アプリ別の入力モード（空になります）\n\
         ・履歴に残さないアプリ（空になります）\n\n\
         キー割り当て・定型文・覚えている履歴・自動起動は変わりません。\
         「OK」か「適用」を押すまでは保存しません。",
    ) || !IsWindow(hwnd).as_bool()
    {
        return;
    }
    let startup = is_checked(hwnd, ID_STARTUP);
    // 確認の間隔も既定に戻す（画面に出している「6 時間おき」と、保存する値を合わせる）。
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().as_mut() {
            context.settings.update.check_every_hours = config::DEFAULT_CHECK_EVERY_HOURS;
        }
    });
    fill_form(hwnd, &Form::from_settings(&Settings::default(), startup));
}

/// 「ログを開く」: log.txt を既定のアプリ（メモ帳など）で開く。
unsafe fn on_open_log(hwnd: HWND) {
    let Some(path) = logging::log_file() else {
        show_message(hwnd, "ログの場所を決められませんでした。", MB_ICONERROR);
        return;
    };
    if !path.exists() {
        show_message(
            hwnd,
            "まだログはありません。\n\n「動作のログを保存する」を ON にして「適用」を押すと、ログを残し始めます。",
            MB_ICONINFORMATION,
        );
        return;
    }
    log::logger().flush();
    let file = wide(&path.display().to_string());
    let result = ShellExecuteW(
        hwnd,
        w!("open"),
        PCWSTR(file.as_ptr()),
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    );
    // 32 以下は失敗（ShellExecuteW の仕様）。
    if result.0 as isize <= 32 {
        show_message(
            hwnd,
            &format!("ログを開けませんでした。\n\n{}", path.display()),
            MB_ICONERROR,
        );
    }
}

/// 「設定フォルダーを開く」: エクスプローラーで settings.json を選んだ状態で開く。
unsafe fn on_open_folder(hwnd: HWND) {
    let Some(path) = config::settings_file() else {
        show_message(hwnd, "設定フォルダーの場所を決められませんでした。", MB_ICONERROR);
        return;
    };
    let (file, params) = if path.exists() {
        ("explorer.exe".to_string(), format!("/select,\"{}\"", path.display()))
    } else {
        let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        (folder, String::new())
    };
    let file = wide(&file);
    let params = wide(&params);
    let result = ShellExecuteW(
        hwnd,
        w!("open"),
        PCWSTR(file.as_ptr()),
        PCWSTR(params.as_ptr()),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    );
    // 32 以下は失敗（ShellExecuteW の仕様）。
    if result.0 as isize <= 32 {
        show_message(
            hwnd,
            &format!("フォルダーを開けませんでした。\n\n{}", path.display()),
            MB_ICONERROR,
        );
    }
}

/// 「使い方を開く」: README の「設定画面」の節をブラウザーで開く。
fn on_help() {
    CONTEXT.with(|c| {
        if let Some(context) = c.borrow().as_ref() {
            let _ = context.tx.send(TrayMessage::OpenSettingsHelp);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文字の中のアクセスキー（`&` の次の文字）。
    fn access_key(text: &str) -> Option<char> {
        text.split_once('&').and_then(|(_, rest)| rest.chars().next())
    }

    /// 閉じているときに実際に占める大きさ（コンボボックスの高さは、開いた一覧も含む）。
    fn rect(item: &Item) -> (i32, i32, i32, i32) {
        let h = if matches!(item.kind, Kind::Combo) { 24 } else { item.h };
        (item.x, item.y, item.x + item.w, item.y + h)
    }

    #[test]
    fn access_keys_are_unique_on_each_page() {
        for (page, name) in PAGES.iter().zip(TAB_NAMES) {
            let mut seen = Vec::new();
            for key in page.iter().chain(FOOT).filter_map(|item| access_key(item.text)) {
                assert!(!seen.contains(&key), "{name}: {key} が重なっています");
                seen.push(key);
            }
        }
    }

    #[test]
    fn a_label_with_an_access_key_is_followed_by_its_field() {
        for page in PAGES {
            for pair in page.windows(2) {
                if matches!(pair[0].kind, Kind::Label) && access_key(pair[0].text).is_some() {
                    let field = !matches!(
                        pair[1].kind,
                        Kind::Label | Kind::Note | Kind::Group | Kind::Button
                    );
                    assert!(field, "{}", pair[0].text);
                }
            }
        }
    }

    #[test]
    fn control_ids_are_unique() {
        let mut ids: Vec<i32> = all_items().iter().map(|item| item.id).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count);
    }

    #[test]
    fn controls_stay_inside_the_window_and_do_not_overlap() {
        // キーの欄と間隔の欄は、同じ場所に出し分ける。
        let interval = [ID_CH_INTERVAL_LABEL, ID_CH_INTERVAL, ID_CH_INTERVAL_UNIT];
        for page in PAGES {
            for without_interval in [true, false] {
                let shown: Vec<&Item> = HEAD
                    .iter()
                    .chain(page)
                    .chain(FOOT)
                    .filter(|item| {
                        let key = (ID_CH_CTRL..=ID_CH_KEY).contains(&item.id)
                            || [ID_CH_KEY_LABEL, ID_CH_PLUS].contains(&item.id);
                        !(if without_interval { interval.contains(&item.id) } else { key })
                    })
                    .collect();
                for (i, a) in shown.iter().enumerate() {
                    let (al, at, ar, ab) = rect(a);
                    assert!(al >= 0 && at >= 0 && ar <= CLIENT_W && ab <= CLIENT_H, "{}", a.id);
                    for b in &shown[i + 1..] {
                        let (bl, bt, br, bb) = rect(b);
                        let apart = ar <= bl || br <= al || ab <= bt || bb <= at;
                        // 枠は、中の欄を囲む。
                        let inside = matches!(a.kind, Kind::Group)
                            && !matches!(b.kind, Kind::Group)
                            && al < bl
                            && br < ar
                            && at < bt
                            && bb < ab;
                        assert!(apart || inside, "{} と {}", a.id, b.id);
                    }
                }
            }
        }
    }
}
