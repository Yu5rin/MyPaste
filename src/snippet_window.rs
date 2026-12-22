//! 定型文の画面。
//!
//! トレイメニューの「定型文の編集...」（または履歴の一覧の右クリック「定型文の編集...」）から開く。
//! 左に定型文の一覧、右に選んだ定型文のグループ・名前・本文を出す。「新規」で書き始め、書いて
//! 「追加」で一覧に足す。一覧で選んで書き換えたものは、別の行に移るときや保存するときに、そのまま
//! 一覧に反映する（「上書き」を押せば、その場で反映する）。「保存して閉じる」を押すと `settings.json` の
//! `snippets` に書き込み、すぐに履歴の一覧の「定型文」タブで使えるようにする（再起動は要らない）。
//!
//! グループを付けた定型文は、一覧に `[グループ] 名前` と出し、同じグループのものを続けて並べる。
//!
//! CSV での読み込み・書き出しもできる（1 列目が名前、2 列目が本文、3 列目がグループ。
//! Excel で編集できる。2 列だけの CSV も読める。読み込みは UTF-8 と Shift_JIS のどちらでもよい）。
//! 名前の決め方・並べ方・検証・CSV の読み書きは [`crate::snippets`] にあり、Linux でもテストできる。

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetDlgItem, IsWindow, PostQuitMessage,
    SendMessageW, SetForegroundWindow, ShowWindow, CBS_AUTOHSCROLL, CBS_DROPDOWN, CB_LIMITTEXT,
    HMENU, LB_GETTOPINDEX, LB_SETCURSEL, LB_SETTOPINDEX, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_DPICHANGED, WM_SETFONT, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::{self, Snippet};
use crate::ui::{
    self, get_text, item, set_text, show_message, Item, Kind, SingleWindow, BN_CLICKED,
    LBN_SELCHANGE,
};
use crate::{actions, snippets};

// --- コントロールの ID ---
const ID_SAVE: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_LIST: i32 = 501;
const ID_UP: i32 = 502;
const ID_DOWN: i32 = 503;
const ID_DELETE: i32 = 504;
const ID_NAME: i32 = 505;
const ID_TEXT: i32 = 506;
const ID_ADD: i32 = 507;
const ID_UPDATE: i32 = 508;
const ID_IMPORT: i32 = 509;
const ID_EXPORT: i32 = 510;
const ID_NEW: i32 = 511;
const ID_GROUP: i32 = 512;

/// 画面の中身の大きさ（96 DPI 基準）。
const CLIENT_W: i32 = 700;
const CLIENT_H: i32 = 460;

/// 画面の構成。並び順がそのまま Tab キーで移る順になる。
/// グループの欄（`ID_GROUP`）は、書き込めるコンボボックスにするため [`create_group_box`] で作る
/// （ここでは位置と大きさだけを使う）。
const ITEMS: &[Item] = &[
    item(600, Kind::Label, "定型文(&L)（この順に一覧に並びます）", 12, 8, 270, 22),
    item(ID_LIST, Kind::ListBox, "", 12, 32, 270, 332),
    item(ID_UP, Kind::Button, "上へ(&U)", 12, 372, 62, 28),
    item(ID_DOWN, Kind::Button, "下へ(&W)", 78, 372, 62, 28),
    item(ID_NEW, Kind::Button, "新規(&N)", 154, 372, 62, 28),
    item(ID_DELETE, Kind::Button, "削除(&D)", 220, 372, 62, 28),
    item(604, Kind::Label, "グループ(&G)（空でもよい。同じグループはまとめて並べます）", 296, 8, 392, 22),
    item(ID_GROUP, Kind::Combo, "", 296, 32, 392, 200),
    item(601, Kind::Label, "名前(&M)（空なら、本文の最初の行を一覧に出します）", 296, 64, 392, 22),
    item(ID_NAME, Kind::Edit, "", 296, 88, 392, 24),
    item(602, Kind::Label, "本文(&B)（改行もそのまま貼り付けます）", 296, 120, 392, 22),
    item(ID_TEXT, Kind::MultiEdit, "", 296, 144, 392, 170),
    item(603, Kind::Note, "{date} は今日の日付、{time} は今の時刻、{datetime} は両方に置き換えて貼り付けます。{ そのものは {{、} は }} と書きます。", 296, 320, 392, 44),
    item(ID_ADD, Kind::Button, "新しい定型文として追加(&A)", 296, 372, 192, 28),
    item(ID_UPDATE, Kind::Button, "選んだ定型文に上書き(&R)", 496, 372, 192, 28),
    item(ID_IMPORT, Kind::Button, "CSV から読み込む(&I)...", 12, 420, 160, 28),
    item(ID_EXPORT, Kind::Button, "CSV に書き出す(&E)...", 178, 420, 160, 28),
    item(ID_SAVE, Kind::DefaultButton, "保存して閉じる", 464, 420, 134, 28),
    item(ID_CANCEL, Kind::Button, "キャンセル", 606, 420, 82, 28),
];

/// 画面のスレッドが持つ状態。
struct Context {
    /// 編集中の定型文（保存するまで settings.json には書かない）。
    list: Vec<Snippet>,
    font: HFONT,
    /// 保存していない変更があるか。
    dirty: bool,
    /// 開いたときの定型文（保存するときに、ほかの場所で足されていないかを確かめる）。
    loaded: Vec<Snippet>,
    /// 右側に出している定型文の位置（`None` は新しく書くとき）。
    shown: Option<usize>,
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// 開いている定型文の画面。
static WINDOW: SingleWindow = SingleWindow::new();

/// 画面が開いているか（尋ねずに更新するとき、編集中に再起動しないように確かめる）。
pub fn is_open() -> bool {
    WINDOW.is_open()
}

/// 定型文の画面を開く。すでに開いていれば手前に出す。定型文は settings.json から読み直す
/// （履歴の一覧から登録したものも出すため）。
pub fn open() {
    WINDOW.open(|| unsafe { thread_main(config::Settings::load().snippets) });
}

/// 開いていれば閉じ（保存はしない）、スレッドが終わるのを待つ。アプリの終了時に呼ぶ。
pub fn close() {
    WINDOW.close();
}

unsafe fn thread_main(list: Vec<Snippet>) {
    // 手で書き換えた設定ファイルの定型文は、改行や名前の前後の空白がそろっていないことがある。
    // そろえておかないと、何も変えていないのに「変更があります」と尋ねてしまう。
    let mut list: Vec<Snippet> = list.into_iter().map(snippets::normalize).collect();
    snippets::sort_by_group(&mut list, None);
    ui::init_common_controls();
    let title = format!("定型文 - アタイの貼り付け v{}", env!("CARGO_PKG_VERSION"));
    let Some(hwnd) = ui::create_top_window(w!("AtaiPasteSnippets"), Some(wnd_proc), &title) else {
        log::error!("定型文の画面を作成できませんでした");
        show_message(HWND::default(), "定型文の画面を開けませんでした。", MB_ICONERROR);
        return;
    };
    let dpi = ui::fit_dpi(GetDpiForWindow(hwnd), CLIENT_W, CLIENT_H);
    let font = ui::create_ui_font(dpi);
    let first = list.first().cloned();
    CONTEXT.with(|c| {
        *c.borrow_mut() = Some(Context {
            loaded: list.clone(),
            shown: (!list.is_empty()).then_some(0),
            list,
            font,
            dirty: false,
        })
    });
    // Tab キーの順を ITEMS の並びのままにするため、グループの欄の前後に分けて作る。
    let group_at = ITEMS.iter().position(|i| i.id == ID_GROUP).unwrap_or(ITEMS.len());
    ui::create_controls(hwnd, &ITEMS[..group_at], font);
    create_group_box(hwnd, font);
    ui::create_controls(hwnd, ITEMS.get(group_at + 1..).unwrap_or(&[]), font);
    refresh_list(hwnd, first.as_ref().map(|_| 0));
    load_editor(hwnd, first.as_ref());
    update_buttons(hwnd);
    ui::place_window(hwnd, dpi, CLIENT_W, CLIENT_H);
    ui::layout(hwnd, ITEMS, dpi);
    WINDOW.set_window(hwnd);

    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    ui::focus(hwnd, if first.is_some() { ID_LIST } else { ID_TEXT });

    ui::run_message_loop(hwnd);

    CONTEXT.with(|c| {
        if let Some(context) = c.borrow_mut().take() {
            let _ = DeleteObject(context.font);
        }
    });
}

fn list_snapshot() -> Vec<Snippet> {
    CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.list.clone()).unwrap_or_default())
}

/// グループの欄を、書き込めるコンボボックス（一覧から選ぶことも、新しく書くこともできる）として作る。
unsafe fn create_group_box(hwnd: HWND, font: HFONT) {
    let instance = GetModuleHandleW(None).unwrap_or_default();
    let control = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("COMBOBOX"),
        PCWSTR::null(),
        WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_VSCROLL.0
                | WS_TABSTOP.0
                | CBS_DROPDOWN as u32
                | CBS_AUTOHSCROLL as u32,
        ),
        0,
        0,
        0,
        0,
        hwnd,
        HMENU(ID_GROUP as isize as *mut core::ffi::c_void),
        instance,
        None,
    );
    if let Ok(control) = control {
        if !font.is_invalid() {
            SendMessageW(control, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        SendMessageW(control, CB_LIMITTEXT, WPARAM(snippets::MAX_GROUP_CHARS), LPARAM(0));
    }
}

/// 一覧を出し直す。グループの欄の選択肢も、今あるグループに合わせる（書いている文字は残す）。
unsafe fn refresh_list(hwnd: HWND, select: Option<usize>) {
    let list = list_snapshot();
    let names: Vec<String> = list.iter().map(snippets::display_name).collect();
    // 入れ直しても、見ていた所からなるべく動かさない（選んだ行が外れるときだけ、あとで動く）。
    let list_box = GetDlgItem(hwnd, ID_LIST).unwrap_or_default();
    let top = SendMessageW(list_box, LB_GETTOPINDEX, WPARAM(0), LPARAM(0)).0;
    ui::set_list_items(hwnd, ID_LIST, &names, None);
    SendMessageW(list_box, LB_SETTOPINDEX, WPARAM(top.max(0) as usize), LPARAM(0));
    let index = select.map_or(-1, |i| i as isize);
    SendMessageW(list_box, LB_SETCURSEL, WPARAM(index as usize), LPARAM(0));
    ui::fit_list_width(hwnd, ID_LIST, &names);
    let typed = get_text(hwnd, ID_GROUP);
    let groups = snippets::groups(&list);
    ui::add_combo_items(hwnd, ID_GROUP, groups.iter().map(String::as_str));
    set_text(hwnd, ID_GROUP, &typed);
}

/// 定型文を右側の欄に入れる（`None` なら空にする）。
unsafe fn load_editor(hwnd: HWND, snippet: Option<&Snippet>) {
    set_text(hwnd, ID_GROUP, snippet.map_or("", |s| s.group.as_str()));
    set_text(hwnd, ID_NAME, snippet.map_or("", |s| s.name.as_str()));
    // 複数行の欄は改行を \r\n で渡す。
    let text = snippet.map_or(String::new(), |s| s.text.replace('\n', "\r\n"));
    set_text(hwnd, ID_TEXT, &text);
}

/// 右側の欄を読み、検証する。誤りがあれば、直すべき欄の ID と理由を返す。
unsafe fn read_editor(hwnd: HWND) -> Result<Snippet, (i32, String)> {
    let group = get_text(hwnd, ID_GROUP);
    let name = get_text(hwnd, ID_NAME);
    let text = get_text(hwnd, ID_TEXT);
    snippets::make_in_group(&group, &name, &text).map_err(|e| {
        let id = if e.contains("グループ") {
            ID_GROUP
        } else if e.contains("名前") {
            ID_NAME
        } else {
            ID_TEXT
        };
        (id, format!("{e}。"))
    })
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match (id, code) {
                (ID_LIST, LBN_SELCHANGE) => on_select(hwnd),
                (ID_ADD, BN_CLICKED) => on_add(hwnd),
                (ID_UPDATE, BN_CLICKED) => on_update(hwnd),
                (ID_DELETE, BN_CLICKED) => on_delete(hwnd),
                (ID_NEW, BN_CLICKED) => on_new(hwnd),
                (ID_UP, BN_CLICKED) => on_move(hwnd, -1),
                (ID_DOWN, BN_CLICKED) => on_move(hwnd, 1),
                (ID_IMPORT, BN_CLICKED) => on_import(hwnd),
                (ID_EXPORT, BN_CLICKED) => on_export(hwnd),
                (ID_SAVE, BN_CLICKED) => on_save(hwnd, false),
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

/// 使えない操作のボタンを灰色にする（選んでいないときの「削除」「上書き」、端での「上へ」「下へ」）。
unsafe fn update_buttons(hwnd: HWND) {
    let selected = ui::list_index(hwnd, ID_LIST);
    let (up, down) = CONTEXT.with(|c| {
        let c = c.borrow();
        let can = |delta| {
            c.as_ref()
                .zip(selected)
                .is_some_and(|(ctx, i)| snippets::can_move(&ctx.list, i, delta))
        };
        (can(-1), can(1))
    });
    for (id, enabled) in [
        (ID_UP, up),
        (ID_DOWN, down),
        (ID_DELETE, selected.is_some()),
        (ID_UPDATE, selected.is_some()),
    ] {
        // 押したボタンが使えなくなるときは、キーで操作できなくならないよう一覧に移る。
        if !enabled && GetDlgItem(hwnd, id).is_ok_and(|button| GetFocus() == button) {
            ui::focus(hwnd, ID_LIST);
        }
        ui::set_enabled(hwnd, id, enabled);
    }
}

/// `index` の定型文を一覧で選び、右側に出す（右側の変更は確かめずに捨てる）。`None` なら選択を
/// 外し、右側を空にする。
unsafe fn show(hwnd: HWND, index: Option<usize>) {
    refresh_list(hwnd, index);
    show_editor(hwnd, index);
}

/// `index` の定型文を右側に出す（一覧では、もう選んであるとき）。
unsafe fn show_editor(hwnd: HWND, index: Option<usize>) {
    let snippet = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        ctx.shown = index.filter(|i| *i < ctx.list.len());
        ctx.shown.and_then(|i| ctx.list.get(i).cloned())
    });
    load_editor(hwnd, snippet.as_ref());
    update_buttons(hwnd);
}

/// 右側に出している定型文の位置（新しく書いているときは `None`）。
fn shown_index() -> Option<usize> {
    CONTEXT.with(|c| {
        c.borrow().as_ref().and_then(|ctx| ctx.shown.filter(|i| *i < ctx.list.len()))
    })
}

/// 定型文を一覧に入れる（`at` があればその位置のものと置き換え、無ければ足す）。同じグループの
/// ものが続くよう並べ直し、`follow` の定型文（`None` なら入れたもの）の、並べ直したあとの位置を返す。
fn store(snippet: Snippet, at: Option<usize>, follow: Option<usize>) -> Option<usize> {
    CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        let at = match at {
            Some(i) => {
                *ctx.list.get_mut(i)? = snippet;
                i
            }
            None => {
                ctx.list.push(snippet);
                ctx.list.len() - 1
            }
        };
        ctx.dirty = true;
        snippets::sort_by_group(&mut ctx.list, Some(follow.unwrap_or(at)))
    })
}

/// 別の操作に移る前に、右側の変更を片付けて、`target` の定型文を出す。直していた定型文は、そのまま
/// 一覧に反映する。反映できないとき（入力の誤り）と、まだ追加していない新しい定型文のときだけ、
/// どうするかを尋ねる（`add_new` なら、新しい定型文は尋ねずに追加する）。追加して `target` が
/// `None` のときは、追加したものを出す。進んでよければ `true`。戻るときは、何も変えない。
unsafe fn leave_editor(hwnd: HWND, target: Option<usize>, add_new: bool) -> bool {
    let shown = shown_index();
    if !editor_differs(hwnd) {
        if target != shown {
            if ui::list_index(hwnd, ID_LIST) == target {
                show_editor(hwnd, target);
            } else {
                show(hwnd, target);
            }
        }
        return true;
    }
    if shown.is_none() && !add_new {
        let answer = ui::ask_choice(
            hwnd,
            "右側に書いた定型文は、まだ一覧に追加されていません。",
            &["追加する", "追加せずに捨てる", "戻る"],
            0,
        );
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        match answer {
            Some(0) => {}
            Some(1) => {
                show(hwnd, target);
                return true;
            }
            _ => return false,
        }
    }
    let checked = read_editor(hwnd).and_then(|snippet| {
        match shown {
            None => snippets::over_limit(list_snapshot().len(), 1).map_or(Ok(()), |e| Err((ID_NAME, e))),
            Some(_) => Ok(()),
        }
        .map(|()| snippet)
    });
    match checked {
        Ok(snippet) => {
            let index = store(snippet, shown, target);
            show(hwnd, index);
            true
        }
        Err((id, message)) => {
            let answer = ui::ask_choice(
                hwnd,
                &format!("右側の内容を、一覧に反映できません。\n\n{message}"),
                &["戻って直す", "変更を捨てる"],
                0,
            );
            if !IsWindow(hwnd).as_bool() {
                return false;
            }
            if answer == Some(1) {
                show(hwnd, target);
                return true;
            }
            ui::focus(hwnd, id);
            false
        }
    }
}

/// 一覧で選んだ定型文を右側に出す。
unsafe fn on_select(hwnd: HWND) {
    let shown = shown_index();
    let selected = ui::list_index(hwnd, ID_LIST);
    if selected != shown && !leave_editor(hwnd, selected, false) && IsWindow(hwnd).as_bool() {
        // 選び直す前の行に戻す（右側の変更を残す）。
        refresh_list(hwnd, shown);
        update_buttons(hwnd);
    }
}

/// 「新規」: 一覧の選択を外し、右側を空にして、新しい定型文を書き始める。
unsafe fn on_new(hwnd: HWND) {
    if !leave_editor(hwnd, None, false) {
        return;
    }
    show(hwnd, None);
    ui::focus(hwnd, ID_NAME);
}

/// 右側が、出している定型文（新しく書くときは空）から変えられているか。
unsafe fn editor_differs(hwnd: HWND) -> bool {
    let shown = CONTEXT.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|ctx| ctx.shown.and_then(|i| ctx.list.get(i).cloned()))
    });
    let group = get_text(hwnd, ID_GROUP);
    let name = get_text(hwnd, ID_NAME);
    let text = get_text(hwnd, ID_TEXT).replace("\r\n", "\n");
    match shown {
        Some(s) => s.group != group.trim() || s.name != name.trim() || s.text != text,
        // グループだけ書いて（選んで）あっても、書き始めたとはみなさない。
        None => !name.trim().is_empty() || !text.trim().is_empty(),
    }
}

/// 右側の内容を、新しい定型文として一覧の最後（グループがあれば、そのグループの最後）に足す。
unsafe fn on_add(hwnd: HWND) {
    let snippet = match read_editor(hwnd) {
        Ok(snippet) => snippet,
        Err((id, message)) => {
            ui::report_invalid(hwnd, id, &message);
            return;
        }
    };
    if let Some(message) = snippets::over_limit(list_snapshot().len(), 1) {
        show_message(hwnd, &message, MB_ICONWARNING);
        return;
    }
    let index = store(snippet, None, None);
    show(hwnd, index);
}

/// 一覧で選んでいる定型文を、右側の内容で書き換える（選んでいないときは押せない）。
unsafe fn on_update(hwnd: HWND) {
    let Some(index) = shown_index() else {
        return;
    };
    match read_editor(hwnd) {
        Ok(snippet) => {
            if editor_differs(hwnd) {
                let index = store(snippet, Some(index), None);
                show(hwnd, index);
            }
        }
        Err((id, message)) => ui::report_invalid(hwnd, id, &message),
    }
}

/// 一覧で選んでいる定型文を消す。
unsafe fn on_delete(hwnd: HWND) {
    let Some(index) = ui::list_index(hwnd, ID_LIST) else {
        return;
    };
    let name = list_snapshot().get(index).map(snippets::display_name).unwrap_or_default();
    if !ui::ask_danger(hwnd, &format!("定型文「{name}」を削除しますか？")) || !IsWindow(hwnd).as_bool()
    {
        return;
    }
    let next = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        if index >= ctx.list.len() {
            return None;
        }
        ctx.list.remove(index);
        ctx.dirty = true;
        (!ctx.list.is_empty()).then(|| index.min(ctx.list.len() - 1))
    });
    show(hwnd, next);
}

/// 一覧で選んでいる定型文を上下に動かす。グループの境目では、グループごと動かす
/// （[`snippets::move_item`]）。
unsafe fn on_move(hwnd: HWND, delta: isize) {
    // 直している途中なら、先に反映する（グループを変えていると、並びも変わるため）。
    if !leave_editor(hwnd, shown_index(), false) {
        return;
    }
    let moved = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        let to = snippets::move_item(&mut ctx.list, ctx.shown?, delta)?;
        ctx.dirty = true;
        ctx.shown = Some(to);
        Some(to)
    });
    if let Some(to) = moved {
        refresh_list(hwnd, Some(to));
    }
    update_buttons(hwnd);
}

/// CSV で選べるファイルの種類。
const CSV_FILTER: &str = "CSV ファイル (*.csv)\0*.csv\0すべてのファイル (*.*)\0*.*\0";

/// 「CSV から読み込む...」: 今の一覧に足すか、置き換える（「保存して閉じる」を押すまでは使わない）。
unsafe fn on_import(hwnd: HWND) {
    if !leave_editor(hwnd, shown_index(), false) {
        return;
    }
    let Some(path) = ui::choose_file(hwnd, false, CSV_FILTER, "csv", "") else {
        return;
    };
    let read = std::fs::metadata(&path)
        .map_err(|e| e.to_string())
        .and_then(|m| {
            if m.len() > config::HOTKEYS_FILE_MAX_BYTES * 4 {
                Err("ファイルが大きすぎます".to_string())
            } else {
                std::fs::read(&path).map_err(|e| e.to_string())
            }
        })
        // Excel の「CSV（コンマ区切り）」は Shift_JIS で保存される。UTF-8 でなければ、そちらで読む。
        .and_then(|bytes| match String::from_utf8(bytes) {
            Ok(text) => Ok(text),
            Err(e) => ui::decode_shift_jis(e.as_bytes())
                .ok_or_else(|| "文字コードを読み取れません（UTF-8 か Shift_JIS の CSV にしてください）".to_string()),
        })
        .and_then(|text| snippets::from_csv(&text));
    let imported = match read {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => {
            show_message(hwnd, "この CSV には定型文がありません。", MB_ICONWARNING);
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
    let current = list_snapshot().len();
    let append = if current == 0 {
        true
    } else {
        let answer = ui::ask_choice(
            hwnd,
            &format!(
                "{} 件の定型文を読み込みます。今ある {current} 件をどうしますか？\n\n\
                 「追加する」: 今の定型文を残して足します（同じグループのものは、続けて並べます）。\n\
                 「置き換える」: 今の定型文をすべて消して、読み込んだものだけにします。",
                imported.len()
            ),
            &["追加する", "置き換える", "キャンセル"],
            0,
        );
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        match answer {
            Some(0) => true,
            Some(1) => {
                let question = format!(
                    "今の {current} 件の定型文を消して、読み込んだ {} 件に置き換えますか？",
                    imported.len()
                );
                if !ui::ask_danger(hwnd, &question) || !IsWindow(hwnd).as_bool() {
                    return;
                }
                false
            }
            _ => return,
        }
    };
    if append {
        if let Some(message) = snippets::over_limit(current, imported.len()) {
            show_message(
                hwnd,
                &format!("読み込めませんでした。\n\n{message}\n\n不要な定型文を減らしてから、もう一度読み込んでください。"),
                MB_ICONWARNING,
            );
            return;
        }
    }
    let count = imported.len();
    let first = CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        let ctx = c.as_mut()?;
        if !append {
            ctx.list.clear();
        }
        let first = ctx.list.len();
        ctx.list.extend(imported);
        ctx.dirty = true;
        // 読み込んだ定型文も、同じグループの所へ並べる。
        snippets::sort_by_group(&mut ctx.list, Some(first))
    });
    if first.is_none() {
        return;
    }
    show(hwnd, first);
    log::info!("定型文を CSV から読み込みました（{count} 件）");
    show_message(
        hwnd,
        &format!("{count} 件の定型文を読み込みました。「保存して閉じる」を押すと、使えるようになります。"),
        MB_ICONINFORMATION,
    );
}

/// 「CSV に書き出す...」: 一覧にある定型文（保存前のものも含む）を CSV にする。
unsafe fn on_export(hwnd: HWND) {
    if !leave_editor(hwnd, shown_index(), false) {
        return;
    }
    let list = list_snapshot();
    if list.is_empty() {
        show_message(hwnd, "書き出す定型文がありません。", MB_ICONWARNING);
        return;
    }
    let Some(path) = ui::choose_file(hwnd, true, CSV_FILTER, "csv", "定型文.csv") else {
        return;
    };
    match std::fs::write(&path, snippets::to_csv(&list)) {
        Ok(()) => show_message(
            hwnd,
            &format!("{} 件の定型文を書き出しました。\n\n{}", list.len(), path.display()),
            MB_ICONINFORMATION,
        ),
        Err(e) => show_message(
            hwnd,
            &format!("書き出せませんでした。\n\n{}\n{e}", path.display()),
            MB_ICONERROR,
        ),
    }
}

/// 「保存して閉じる」: settings.json に書き、すぐに使えるようにして閉じる。`add_new` なら、まだ追加して
/// いない新しい定型文も、尋ねずに追加してから保存する。
unsafe fn on_save(hwnd: HWND, add_new: bool) {
    // 直している途中のものはそのまま反映する。まだ追加していない新しい定型文は、押し忘れると
    // 保存されないので、追加するかを尋ねる。
    if !leave_editor(hwnd, shown_index(), add_new) {
        return;
    }
    let loaded = CONTEXT.with(|c| c.borrow().as_ref().map(|ctx| ctx.loaded.clone()).unwrap_or_default());
    // 同じ名前の定型文を、この画面で新しく作っていたら知らせる（前からあるものは、毎回は知らせない）。
    let known = snippets::duplicate_names(&loaded);
    let same: Vec<String> = snippets::duplicate_names(&list_snapshot())
        .into_iter()
        .filter(|name| !known.contains(name))
        .collect();
    if let Some(first) = same.first() {
        let others = if same.len() > 1 {
            format!("など {} 組", same.len())
        } else {
            String::new()
        };
        let answer = ui::ask_choice(
            hwnd,
            &format!(
                "同じ名前の定型文があります（「{first}」{others}）。\n\n\
                 キー割り当ての「定型文を貼り付け」は名前で選ぶため、上にあるものだけが貼り付けられます。",
            ),
            &["このまま保存する", "戻る"],
            1,
        );
        if answer != Some(0) {
            return;
        }
    }
    // 確かめている間に、アプリの終了で画面が閉じられていたら、保存しない。
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    // 開いている間に、ほかの場所（履歴の一覧の「定型文に登録」など）で足された定型文があれば、
    // 消してしまわないよう、残すかを尋ねる。
    let current = list_snapshot();
    let added: Vec<Snippet> = config::Settings::load()
        .snippets
        .into_iter()
        // 開いたときと同じそろえ方をしてから比べる（そろえないと、手で書いた定型文を
        // 「ほかの場所で足された」と数えてしまう）。
        .map(snippets::normalize)
        .filter(|s| !loaded.contains(s) && !current.contains(s))
        .collect();
    if !added.is_empty() {
        let answer = ui::ask_choice(
            hwnd,
            &format!(
                "この画面を開いたあとで、ほかの場所で定型文が {} 件足されています\n\
                 （履歴の一覧の「定型文に登録」など）。",
                added.len()
            ),
            &["残して保存する", "消して保存する", "戻る"],
            0,
        );
        match answer {
            Some(0) => {
                if let Some(message) = snippets::over_limit(current.len(), added.len()) {
                    show_message(hwnd, &format!("保存できませんでした。\n\n{message}"), MB_ICONWARNING);
                    return;
                }
                CONTEXT.with(|c| {
                    if let Some(ctx) = c.borrow_mut().as_mut() {
                        ctx.list.extend(added);
                        // 並べ直しても、右側に出しているものの位置を保つ（保存に失敗して画面に
                        // 残ったときに、別の定型文を書き換えないように）。
                        ctx.shown = snippets::sort_by_group(&mut ctx.list, ctx.shown);
                    }
                });
                show(hwnd, shown_index());
            }
            Some(1) => {}
            _ => return,
        }
    }
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let list = list_snapshot();
    if let Err(e) = config::save_snippets(&list) {
        log::error!("定型文の保存に失敗: {e}");
        show_message(hwnd, &format!("定型文を保存できませんでした。\n\n{e}"), MB_ICONERROR);
        return;
    }
    log::info!("定型文を保存しました（{} 件）", list.len());
    actions::set_snippets(list);
    CONTEXT.with(|c| {
        if let Some(ctx) = c.borrow_mut().as_mut() {
            ctx.dirty = false;
        }
    });
    let _ = DestroyWindow(hwnd);
}

/// 「キャンセル」・閉じるボタン: 保存していない変更があれば、保存するかを尋ねてから閉じる。
unsafe fn on_close(hwnd: HWND) {
    let unadded = shown_index().is_none() && editor_differs(hwnd);
    let dirty =
        CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|ctx| ctx.dirty)) || editor_differs(hwnd);
    if dirty {
        let text = if unadded {
            "保存していない変更があります（右側に書いた、まだ追加していない定型文も含みます）。"
        } else {
            "保存していない変更があります。"
        };
        let answer = ui::ask_choice(hwnd, text, &["保存する", "保存しない", "戻る"], 0);
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        match answer {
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
