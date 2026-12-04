//! 低レベルキーボードフック（WH_KEYBOARD_LL）。
//!
//! 対象アプリ（既定は Excel）が最前面かつ ON 状態のときに限り、設定したキーの
//! 組み合わせ（既定は `Ctrl+B`）を握りつぶして `Ctrl+Shift+V` を送出する。
//! それ以外のキーやアプリはそのまま通過させる。
//!
//! キーの組み合わせと対象アプリは [`configure`] で起動中にも差し替えられる
//! （設定画面で保存したとき）。
//!
//! さらに、キー割り当て（[`crate::hotkey_rules`]）で登録したキーを捕まえて、
//! その動作の実行を [`crate::actions`] に頼む（[`set_rules`]）。値貼り付けのキーが
//! 先に効き、キー割り当ては上から順に調べて最初に当てはまったものだけを使う。
//!
//! クリップボードの履歴の一覧を出す操作（キーの組み合わせ、または Ctrl などの 2 回押し）も
//! ここで捕まえる（[`set_history_trigger`]）。キー割り当ての ON/OFF にはかかわらず効く。
//!
//! キー割り当てのきっかけは、キーの組み合わせ（左右の指定つき）のほか、修飾キーだけ・
//! 修飾キーの 2 回押し・マウスの中央や横のボタンとホイール・文字の入力も捕まえる。
//! 「キーを別のキーに置き換える」は、押したキーを握りつぶして代わりのキーを押し、離したときに
//! 離す。判断のロジックは [`crate::trigger_logic`] と [`crate::typed_buffer`]。
//!
//! キー割り当て画面のための、きっかけの入力待ち受け（[`capture_start`]）と、マクロにする
//! 操作の記録（[`record_start`]）もここで行う。
//!
//! フックの中では待たず、重い処理もしない（Windows は遅いフックを外してしまう）。動作の実行は
//! [`crate::actions`] の別のスレッドに頼む。
//!
//! ON/OFF 状態はメモリ上（[`ENABLED`]）にのみ保持し、終了時にリセットされる。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, RwLock};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, ToUnicodeEx, VIRTUAL_KEY, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSLLHOOKSTRUCT,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEWHEEL,
    WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};

use crate::clip_history::{DoubleTap, Modifier};
use crate::hotkey_rules::{Action, ModSides, MouseButtonTrigger, Rule, Trigger};
use crate::macros::RecordedEvent;
use crate::remap_logic::{self, Hotkey};
use crate::trigger_logic::{
    self, AloneTracker, CaptureInput, CaptureMachine, CaptureStatus, HeldMods, KeySet, MouseEvent,
    RemapPhase, RemapTracker, RuleTable, SwallowedKeys, WheelAccumulator,
};
use crate::typed_buffer::TypedBuffer;
use crate::{actions, excel_check, sendinput};

/// ON/OFF 状態（起動時 ON、メモリのみ・終了時リセット）。
static ENABLED: AtomicBool = AtomicBool::new(true);

/// 設置済みフックハンドルの生ポインタ値。0 は未設置。
static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);

/// リマップ中のキー（仮想キーコード。0 はリマップしていない）。押しっぱなし
/// （オートリピート）で何度も貼り付けが走らないよう、最初の押下でのみ送出し、
/// 離すまでの押下と、対応する解放を握りつぶすために使う。
static ACTIVE_VK: AtomicU32 = AtomicU32::new(0);
/// [`ACTIVE_VK`] のキーを、最後に握りつぶした時刻（フックに届いた時刻。ミリ秒）。
static ACTIVE_TIME: AtomicU32 = AtomicU32::new(0);
/// 握りつぶしているキーの「離した」を見逃した（UAC の画面や、管理者として動くアプリの上で
/// 離された）とみなすまでの時間。押しっぱなしの間はオートリピートが届き続けるので、
/// これだけ途切れたら、もう離されている。
const ACTIVE_STALE_MS: u32 = 1500;

/// 握りつぶすキーを覚える。「離した」が届かないキー（英数など）は覚えない（覚えると、
/// 次に押したときに押しっぱなしの繰り返しとみなして握りつぶしてしまう）。
fn set_active(vk: u32, time: u32) {
    if trigger_logic::no_key_up(vk) {
        return;
    }
    ACTIVE_TIME.store(time, Ordering::SeqCst);
    ACTIVE_VK.store(vk, Ordering::SeqCst);
}

/// 起動するキーの組み合わせ（[`Hotkey::pack`] の値）。既定は Ctrl+B。
static HOTKEY: AtomicU32 = AtomicU32::new(0x0142);

/// 対象アプリのプロセス名（大文字）。
static TARGET_APPS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// クリップボードの履歴の一覧を出すキーの組み合わせ（[`Hotkey::pack`] の値。0 は使わない）。
static HISTORY_HOTKEY: AtomicU32 = AtomicU32::new(0);
/// 履歴の一覧を出す 2 回押しのキー（0 = 使わない、1 = Ctrl、2 = Shift、3 = Alt）と間隔（ミリ秒）。
static HISTORY_DOUBLE_TAP: AtomicU32 = AtomicU32::new(0);
static HISTORY_DOUBLE_TAP_MS: AtomicU32 = AtomicU32::new(400);

thread_local! {
    /// 2 回押しの判定（フックのスレッドだけで使う）。
    static DOUBLE_TAP: RefCell<DoubleTap> = RefCell::new(DoubleTap::default());
}

/// クリップボードの履歴の一覧を出す操作を決める。どちらも `None` なら、キーでは出さない。
pub fn set_history_trigger(hotkey: Option<Hotkey>, double_tap: Option<Modifier>, interval_ms: u32) {
    HISTORY_HOTKEY.store(hotkey.map_or(0, |h| h.pack()), Ordering::SeqCst);
    let code = match double_tap {
        None => 0,
        Some(Modifier::Ctrl) => 1,
        Some(Modifier::Shift) => 2,
        Some(Modifier::Alt) => 3,
    };
    HISTORY_DOUBLE_TAP.store(code, Ordering::SeqCst);
    HISTORY_DOUBLE_TAP_MS.store(interval_ms, Ordering::SeqCst);
}

fn history_hotkey() -> Option<Hotkey> {
    match HISTORY_HOTKEY.load(Ordering::SeqCst) {
        0 => None,
        packed => Some(Hotkey::unpack(packed)),
    }
}

fn history_double_tap() -> Option<Modifier> {
    match HISTORY_DOUBLE_TAP.load(Ordering::SeqCst) {
        1 => Some(Modifier::Ctrl),
        2 => Some(Modifier::Shift),
        3 => Some(Modifier::Alt),
        _ => None,
    }
}

/// アプリが「離した」を送った（[`mark_released_by_us`]）が、利用者はまだ押したままの
/// 修飾キー（[`MOD_CTRL`] などのビット）。`GetAsyncKeyState` はアプリが送った「離した」も
/// 反映するので、修飾キーを押したまま割り当てたキーを続けて押したときに、2 回目が一致しなく
/// なる。それを防ぐため、利用者が実際に離す（または押し直す）までは押されているとみなす。
static RELEASED_BY_US: AtomicU32 = AtomicU32::new(0);
/// [`RELEASED_BY_US`] に最後に印を付けた時刻（`GetTickCount`）。
static RELEASED_AT: AtomicU32 = AtomicU32::new(0);
/// 印を信じる時間。利用者が離したことを見逃すと印が残り、押していない修飾キーを押していると
/// みなし続けてしまうので、これを過ぎた印は捨てる。
const RELEASED_STALE_MS: u32 = 5000;
const MOD_CTRL: u32 = 1;
const MOD_SHIFT: u32 = 2;
const MOD_ALT: u32 = 4;
const MOD_WIN: u32 = 8;

/// アプリが修飾キーの「離した」を送ることを知らせる（[`crate::sendinput`] が、送る直前に呼ぶ）。
///
/// その時点で実際に押されているものだけに印を付ける。利用者がすでに離していた修飾キーに
/// 印を付けると、次に押すまで「押されている」と誤解し続けてしまうため。
pub fn mark_released_by_us(ctrl: bool, shift: bool, alt: bool, win: bool) {
    let bits = (u32::from(ctrl && is_down(VK_CONTROL)) * MOD_CTRL)
        | (u32::from(shift && is_down(VK_SHIFT)) * MOD_SHIFT)
        | (u32::from(alt && is_down(VK_MENU)) * MOD_ALT)
        | (u32::from(win && (is_down(VK_LWIN) || is_down(VK_RWIN))) * MOD_WIN);
    if bits != 0 {
        RELEASED_AT.store(unsafe { GetTickCount() }, Ordering::SeqCst);
        RELEASED_BY_US.fetch_or(bits, Ordering::SeqCst);
        // 印を付けている間に、利用者がもう離していた（フックが印を消したあとに付けてしまった）
        // 修飾キーは、印を外す。
        let released = (u32::from(!is_down(VK_CONTROL)) * MOD_CTRL)
            | (u32::from(!is_down(VK_SHIFT)) * MOD_SHIFT)
            | (u32::from(!is_down(VK_MENU)) * MOD_ALT)
            | (u32::from(!is_down(VK_LWIN) && !is_down(VK_RWIN)) * MOD_WIN);
        RELEASED_BY_US.fetch_and(!(bits & released), Ordering::SeqCst);
    }
}

/// アプリが Ctrl の「離した」を送ったが、利用者はまだ Ctrl を押したままか
/// （[`mark_released_by_us`] の印が残っているか）。
pub fn ctrl_released_by_us() -> bool {
    RELEASED_BY_US.load(Ordering::SeqCst) & MOD_CTRL != 0
}

/// アプリが離した Ctrl・Shift を、利用者がまだ押しているなら押し直す（動作のあとで呼ぶ）。
///
/// 押し直さないと、Ctrl を押したまま割り当てのキーを押し、続けて `S` を押したときに、
/// Windows は Ctrl が離されていると思っているので、保存ではなく `s` が入力されてしまう。
/// Alt と Win は、押し直すとメニューやスタートが開くことがあるので、押し直さない。
pub fn repress_released_modifiers() {
    let mut pressed = 0;
    for (bit, vk) in [(MOD_CTRL, VK_CONTROL), (MOD_SHIFT, VK_SHIFT)] {
        if RELEASED_BY_US.load(Ordering::SeqCst) & bit == 0 {
            continue;
        }
        sendinput::press_modifier(vk.0);
        pressed += 1;
        // 押し直す間に利用者が離していたら（フックが印を消している）、離した状態に戻す。
        if RELEASED_BY_US.fetch_and(!bit, Ordering::SeqCst) & bit == 0 {
            sendinput::release_modifier(vk.0);
        }
    }
    if pressed == 2 {
        // Ctrl+Shift だけを押して離すと、入力方式を切り替える Windows のホットキーになることがある。
        sendinput::tap_mask();
    }
}

/// 修飾キーの仮想キーコードを、[`MOD_CTRL`] などのビットにする。修飾キーでなければ 0。
fn modifier_bit(vk: u32) -> u32 {
    match vk {
        0x11 | 0xA2 | 0xA3 => MOD_CTRL,
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT,
        0x12 | 0xA4 | 0xA5 => MOD_ALT,
        0x5B | 0x5C => MOD_WIN,
        _ => 0,
    }
}

/// キー割り当て（有効で読めるものだけ）と、フックで素早く引くための表。
struct Compiled {
    rules: Vec<Rule>,
    table: RuleTable,
}

static RULES: RwLock<Option<Compiled>> = RwLock::new(None);

/// 文字の入力をきっかけにする割り当てがあるか（無ければ、打った文字を調べる手間をかけない）。
static HAS_TYPED: AtomicBool = AtomicBool::new(false);

/// キー割り当てを使うか（トレイメニューで切り替える。起動時 ON、メモリのみ）。
static RULES_ENABLED: AtomicBool = AtomicBool::new(true);

/// キー割り当てを差し替える（起動時と、キー割り当て画面で保存したとき）。
///
/// きっかけの種類とキー（ボタン）ごとの表をここで作っておき、フックでは押されたキーの
/// 分だけを調べる。置き換え中のキーは、割り当てが変わっても、離したときに正しく離す。
pub fn set_rules(rules: Vec<Rule>) {
    let table = RuleTable::build(&rules);
    HAS_TYPED.store(!table.typed().is_empty(), Ordering::SeqCst);
    let compiled = Some(Compiled { rules, table });
    match RULES.write() {
        Ok(mut current) => *current = compiled,
        Err(poisoned) => *poisoned.into_inner() = compiled,
    }
    reset_transient();
}

/// キー割り当てを使うか。
pub fn rules_enabled() -> bool {
    RULES_ENABLED.load(Ordering::SeqCst)
}

/// キー割り当ての ON/OFF を決める（起動時と、設定を読み込んだとき）。
pub fn set_rules_enabled(value: bool) {
    RULES_ENABLED.store(value, Ordering::SeqCst);
}

/// キー割り当ての ON/OFF を反転し、反転後の状態を返す。
pub fn toggle_rules() -> bool {
    !RULES_ENABLED.fetch_xor(true, Ordering::SeqCst)
}

/// キー割り当てを読む（使わない設定のときや、まだ無いときは `None`）。
fn with_rules<R>(f: impl FnOnce(&Compiled) -> R) -> Option<R> {
    if !rules_enabled() {
        return None;
    }
    let guard = match RULES.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.as_ref().map(f)
}

/// 前面のアプリのプロセス名（割り当てのアプリの範囲を確かめるときに、1 回の出来事につき
/// 1 回だけ調べる）。
#[derive(Default)]
struct Foreground(Option<Option<String>>);

impl Foreground {
    /// その割り当てが、前面のアプリで効くか。アプリを限らない割り当てでは、何も調べない。
    fn applies(&mut self, rule: &Rule) -> bool {
        if rule.apps.is_empty() && rule.exclude_apps.is_empty() {
            return true;
        }
        let name = self.0.get_or_insert_with(excel_check::foreground_process_name);
        rule.applies_to(name.as_deref())
    }
}

/// 押されたキー（そろえた仮想キーコード）に当てはまるキー割り当てを探す（動作と、その割り当ての
/// キーの組み合わせ）。キーの置き換えは含まない（[`find_remap_key`]）。
fn find_rule(vk: u32) -> Option<(Action, Hotkey)> {
    with_rules(|c| {
        // まずキー本体で絞る（ほとんどのキーはここで外れ、余計な問い合わせをしない）。
        let candidates = c.table.keys(vk);
        if candidates.is_empty() {
            return None;
        }
        let mut foreground = Foreground::default();
        for &index in candidates {
            let rule = &c.rules[index];
            let Trigger::Key { hotkey, sides } = &rule.trigger else {
                continue;
            };
            if trigger_logic::is_remap(rule) || !rule_modifiers_match(hotkey, sides) {
                continue;
            }
            if foreground.applies(rule) {
                return Some((rule.action.clone(), rule.hotkey()));
            }
        }
        None
    })
    .flatten()
}

/// 押されたキー（修飾キー以外）を置き換える割り当てを探す。置き換えは、押している修飾キーに
/// かかわらず効く（Shift を押しながらでも置き換える）。
fn find_remap_key(vk: u32) -> Option<Hotkey> {
    with_rules(|c| {
        let mut foreground = Foreground::default();
        c.table
            .keys(vk)
            .iter()
            .map(|&index| &c.rules[index])
            .filter(|rule| trigger_logic::is_remap(rule))
            .find(|rule| foreground.applies(rule))
            .and_then(trigger_logic::remap_target)
    })
    .flatten()
}

/// 修飾キーだけのきっかけで、押された修飾キー（左右を分けた `vk`）に当てはまる割り当てを探す。
/// `remap` が真なら置き換えだけ、偽なら置き換え以外だけ。
fn find_alone_rule(vk: u32, remap: bool) -> Option<Action> {
    with_rules(|c| {
        let mut foreground = Foreground::default();
        c.table
            .alone()
            .iter()
            .map(|&index| &c.rules[index])
            .filter(|rule| {
                trigger_logic::is_remap(rule) == remap
                    && matches!(rule.trigger, Trigger::ModifierAlone { vk: rule_vk } if trigger_logic::modifier_vk_matches(rule_vk, vk))
            })
            .find(|rule| foreground.applies(rule))
            .map(|rule| rule.action.clone())
    })
    .flatten()
}

/// 2 回押しのきっかけに当てはまる割り当てを探す。
fn find_double_rule(key: Modifier) -> Option<Action> {
    with_rules(|c| {
        let mut foreground = Foreground::default();
        c.table
            .double(key)
            .iter()
            .map(|&index| &c.rules[index])
            .find(|rule| foreground.applies(rule))
            .map(|rule| rule.action.clone())
    })
    .flatten()
}

/// その修飾キーの 2 回押しをきっかけにする割り当てがあるか（アプリの範囲は見ない）。
fn has_double_rule(key: Modifier) -> bool {
    with_rules(|c| !c.table.double(key).is_empty()).unwrap_or(false)
}

/// マウスのきっかけに当てはまる割り当てを探す（動作と、きっかけの修飾キー）。
fn find_mouse_rule(button: MouseButtonTrigger) -> Option<(Action, Hotkey)> {
    with_rules(|c| {
        let candidates = c.table.mouse(button);
        if candidates.is_empty() {
            return None;
        }
        let mut foreground = Foreground::default();
        for &index in candidates {
            let rule = &c.rules[index];
            let Trigger::Mouse { hotkey, sides, .. } = &rule.trigger else {
                continue;
            };
            if rule_modifiers_match(hotkey, sides) && foreground.applies(rule) {
                return Some((rule.action.clone(), rule.hotkey()));
            }
        }
        None
    })
    .flatten()
}

/// キーの組み合わせと対象アプリを設定する（起動時と、設定画面で保存したとき）。
pub fn configure(hotkey: Hotkey, target_apps: Vec<String>) {
    HOTKEY.store(hotkey.pack(), Ordering::SeqCst);
    match TARGET_APPS.write() {
        Ok(mut apps) => *apps = target_apps,
        Err(poisoned) => *poisoned.into_inner() = target_apps,
    }
}

/// 現在のキーの組み合わせ。
pub fn hotkey() -> Hotkey {
    Hotkey::unpack(HOTKEY.load(Ordering::SeqCst))
}

/// 最前面のウィンドウが対象アプリか。
fn is_target_foreground() -> bool {
    let apps = match TARGET_APPS.read() {
        Ok(apps) => apps,
        Err(poisoned) => poisoned.into_inner(),
    };
    excel_check::is_target_foreground(&apps)
}

/// 現在 ON かどうか。
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// ON/OFF を明示的に設定する。
#[allow(dead_code)]
pub fn set_enabled(value: bool) {
    ENABLED.store(value, Ordering::SeqCst);
}

/// ON/OFF を反転し、反転後の状態を返す。
pub fn toggle() -> bool {
    // fetch_xor で真をトグルし、反転後の値を返す。
    let previous = ENABLED.fetch_xor(true, Ordering::SeqCst);
    !previous
}

/// キーボードフックを設置する。メッセージループを回すスレッドから呼ぶこと。
pub fn install() -> windows::core::Result<()> {
    unsafe {
        let hmod = GetModuleHandleW(None)?;
        let hook = SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_keyboard_proc),
            HINSTANCE(hmod.0),
            0,
        )?;
        HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
        // マウスのボタンを押したことを知るためのフック（Ctrl+クリックを 2 回したのを、Ctrl の
        // 2 回押しと数えないように）。設置できなくても、キーボードの動作には影響しない。
        match SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), HINSTANCE(hmod.0), 0) {
            Ok(mouse) => MOUSE_HOOK_HANDLE.store(mouse.0 as isize, Ordering::SeqCst),
            Err(e) => log::warn!("マウスのフックを設置できませんでした: {e}"),
        }
    }
    Ok(())
}

/// 設置済みのマウスのフック。0 は未設置。
static MOUSE_HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);

/// キーボードフックを解除する（リソースリーク防止のため終了時に必ず呼ぶ）。
pub fn uninstall() {
    let mouse = MOUSE_HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if mouse != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(mouse as *mut core::ffi::c_void));
        }
    }
    let raw = HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(raw as *mut core::ffi::c_void));
        }
    }
}

/// 指定した仮想キーが現在押されているか。
fn is_down(vk: VIRTUAL_KEY) -> bool {
    // GetAsyncKeyState の最上位ビット（0x8000）が押下状態を表す。
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
}

/// 押されている修飾キー（左右別）。フックの中では、いま届いている出来事の前までの状態を表す。
fn held_mods() -> HeldMods {
    HeldMods::read(|vk| is_down(VIRTUAL_KEY(vk as u16)))
}

/// アプリが「離した」を送ったが利用者はまだ押している修飾キー（[`RELEASED_BY_US`]）。
/// 古くなった印は捨てる。
fn released_by_us_bits() -> u32 {
    let ours = RELEASED_BY_US.load(Ordering::SeqCst);
    if ours != 0
        && unsafe { GetTickCount() }.wrapping_sub(RELEASED_AT.load(Ordering::SeqCst)) > RELEASED_STALE_MS
    {
        RELEASED_BY_US.store(0, Ordering::SeqCst);
        return 0;
    }
    ours
}

/// 修飾キー（`bit`）の押下が、アプリが「離した」を送ったあとの、利用者が押したままの繰り返しか。
///
/// 印があるのに Windows からは離されて見えるなら、利用者は離していない（離せば印は消える）ので、
/// 繰り返しとみなす。マクロの実行中は、印が古くならないようにする。
fn released_by_us_repeat(bit: u32) -> bool {
    if released_by_us_bits() & bit == 0 {
        return false;
    }
    let windows_down = match bit {
        MOD_CTRL => is_down(VK_CONTROL),
        MOD_SHIFT => is_down(VK_SHIFT),
        MOD_ALT => is_down(VK_MENU),
        _ => is_down(VK_LWIN) || is_down(VK_RWIN),
    };
    if windows_down {
        return false;
    }
    if actions::macro_running() {
        RELEASED_AT.store(unsafe { GetTickCount() }, Ordering::SeqCst);
    }
    true
}

/// 押されている修飾キーが、設定した組み合わせとちょうど一致するか。
///
/// アプリが「離した」を送ったが利用者はまだ押している修飾キー（[`RELEASED_BY_US`]）も、
/// 押されているものとして数える。
fn modifiers_match(hotkey: &Hotkey) -> bool {
    let ours = released_by_us_bits();
    let held = |vk_down: bool, bit: u32| vk_down || ours & bit != 0;
    let matched = held(is_down(VK_CONTROL), MOD_CTRL) == hotkey.ctrl
        && held(is_down(VK_SHIFT), MOD_SHIFT) == hotkey.shift
        && held(is_down(VK_MENU), MOD_ALT) == hotkey.alt
        && held(is_down(VK_LWIN) || is_down(VK_RWIN), MOD_WIN) == hotkey.win;
    if matched && ours != 0 {
        // 印のおかげで一致した（Alt を押したまま続けて押している）。使われている間は、印を
        // 古くなったとみなさない。
        RELEASED_AT.store(unsafe { GetTickCount() }, Ordering::SeqCst);
    }
    matched
}

/// キー割り当てのきっかけの修飾キー（左右の指定つき）と、押されている修飾キーがちょうど一致するか。
/// 左右を指定していなければ [`modifiers_match`] と同じ。
fn rule_modifiers_match(hotkey: &Hotkey, sides: &ModSides) -> bool {
    if *sides == ModSides::ANY {
        return modifiers_match(hotkey);
    }
    let ours = released_by_us_bits();
    let matched = trigger_logic::mods_match(&held_mods(), ours, hotkey, sides);
    if matched && ours != 0 {
        RELEASED_AT.store(unsafe { GetTickCount() }, Ordering::SeqCst);
    }
    matched
}

// ---- フックのスレッドだけで使う状態 ----

/// 修飾キーの 2 回押しのきっかけの間隔（ミリ秒）。クリップボードの履歴の 2 回押しとは別に決める。
const RULE_DOUBLE_TAP_MS: u32 = 400;

/// 一時的な判定（修飾キーだけ・2 回押し・打った文字）を捨てる合図。数が変わったら、フックが
/// 次の出来事で捨てる（入力待ち受けや記録の始めと終わり、割り当ての差し替えで変える）。
static RESET_GENERATION: AtomicU32 = AtomicU32::new(0);

fn reset_transient() {
    RESET_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// フックのスレッドだけが使う状態（キーボードとマウスのフックは同じスレッドで呼ばれる）。
#[derive(Default)]
struct HookState {
    generation: u32,
    /// 修飾キーだけのきっかけ。
    alone: AloneTracker,
    /// 修飾キーの 2 回押しのきっかけ（[`trigger_logic::double_index`] の順）。
    doubles: [DoubleTap; 3],
    /// 打った文字と、それを打ったウィンドウ。
    typed: TypedBuffer,
    typed_window: isize,
    /// 置き換え中のキー。
    remaps: RemapTracker,
    /// 押下を握りつぶしたので、押しっぱなしの繰り返しと「離した」も握りつぶすキー。
    pending_ups: SwallowedKeys,
    /// 押下を握りつぶしたので、「離した」も握りつぶすマウスのボタン（[`trigger_logic::button_slot`]）。
    pending_buttons: KeySet,
    /// ホイールのきっかけで、回した量を足したもの。
    wheel: WheelAccumulator,
}

impl HookState {
    /// 捨てる合図が来ていたら、一時的な判定を捨てる。置き換え中のキーと、握りつぶす「離した」は
    /// 残す（押したものは必ず離す）。
    fn sync(&mut self) {
        let generation = RESET_GENERATION.load(Ordering::SeqCst);
        if generation != self.generation {
            self.generation = generation;
            self.alone.reset();
            for d in &mut self.doubles {
                d.reset();
            }
            self.typed.clear();
        }
    }
}

thread_local! {
    static HOOK_STATE: RefCell<HookState> = RefCell::new(HookState::default());
}

/// フックの状態を使う。使っている最中に呼ばれた（起きないはずだが）ときは `None`。
fn with_state<R>(f: impl FnOnce(&mut HookState) -> R) -> Option<R> {
    HOOK_STATE.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

/// 置き換え先が押す修飾キー（[`MOD_CTRL`] などのビット）。
fn remap_modifier_bits(to: &Hotkey) -> u32 {
    modifier_bit(to.vk)
        | (u32::from(to.ctrl) * MOD_CTRL)
        | (u32::from(to.shift) * MOD_SHIFT)
        | (u32::from(to.alt) * MOD_ALT)
        | (u32::from(to.win) * MOD_WIN)
}

/// 置き換え先を、押す・離す。
fn send_remap(to: &Hotkey, phase: RemapPhase) {
    let bits = remap_modifier_bits(to);
    match phase {
        RemapPhase::Repeat => {
            // 修飾キーへの置き換えで、動作の途中にアプリが離した（印がある）なら、押しっぱなしの
            // 繰り返しで押し直さない（動作の途中で修飾キーが戻ってしまう）。動作のあとで押し直す。
            let bit = modifier_bit(to.vk);
            if bit != 0 && released_by_us_bits() & bit != 0 {
                return;
            }
        }
        RemapPhase::Up => {
            // 置き換えで押した修飾キーを離すので、「アプリが離したが利用者はまだ押している」の印も
            // 消す（残すと、動作のあとで押し直して、押されたままになる）。
            RELEASED_BY_US.fetch_and(!bits, Ordering::SeqCst);
        }
        RemapPhase::Down => {}
    }
    if bits & MOD_CTRL != 0 && phase != RemapPhase::Repeat {
        // 履歴の一覧は、Ctrl を押しているかをキーの出来事で覚えている。置き換えで押した Ctrl も
        // 知らせる（修飾キーなので、一覧へのキーとしては扱われない）。
        crate::history_window::hook_key(0x11, phase == RemapPhase::Down);
    }
    sendinput::send_key_events(trigger_logic::remap_events(to, phase).as_slice());
}

/// 動作の実行を頼む。動作は文字を打ったり入力位置を変えたりするので、打った文字の覚えは捨てる。
fn dispatch(action: Action, held: Hotkey) {
    with_state(|s| s.typed.clear());
    actions::dispatch(action, held);
}

/// 低レベルマウスフックのコールバック。
unsafe extern "system" fn low_level_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if handle_mouse(wparam.0 as u32, mouse) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// マウスの出来事を扱う。握りつぶすなら真。
unsafe fn handle_mouse(message: u32, mouse: &MSLLHOOKSTRUCT) -> bool {
    // ボタンを押したら 2 回押しの数えを戻す（Ctrl+クリックを 2 回したのを、Ctrl の 2 回押しと
    // 数えないように）。
    if matches!(
        message,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    ) {
        DOUBLE_TAP.with(|d| d.borrow_mut().reset());
        crate::ime_indicator::note_click();
        // 履歴の一覧を出している間に、その外を押したら閉じる。
        crate::history_window::hook_mouse_down(mouse.pt.x, mouse.pt.y);
    }
    if message == WM_MOUSEWHEEL {
        // 履歴の一覧の上でのホイールは、一覧に渡す（一覧は前面ではないので、届かないことがある）。
        let delta = i32::from((mouse.mouseData >> 16) as u16 as i16);
        if crate::history_window::hook_mouse_wheel(mouse.pt.x, mouse.pt.y, delta) {
            return true;
        }
    }
    // 自分が送った入力・注入入力は対象外。
    if mouse.flags & LLMHF_INJECTED != 0 || mouse.dwExtraInfo == sendinput::EXTRA_INFO_SIGNATURE {
        return false;
    }
    let Some(event) = trigger_logic::mouse_event(message, mouse.mouseData) else {
        return false;
    };
    // 握りつぶした押下に対応する「離した」。
    let swallowed_up = with_state(|s| {
        s.sync();
        match event {
            MouseEvent::Button { button, down: false } => {
                s.pending_buttons.take(trigger_logic::button_slot(button))
            }
            MouseEvent::Button { down: true, .. } => {
                // ボタンを押したら、修飾キーだけ・2 回押し・打った文字の判定をやり直す。
                s.alone.reset();
                for d in &mut s.doubles {
                    d.reset();
                }
                s.typed.clear();
                false
            }
            MouseEvent::Wheel { .. } => {
                // Ctrl+ホイールで拡大したあとの Ctrl を、単独で押したと数えない。
                s.alone.reset();
                false
            }
        }
    })
    .unwrap_or(false);
    if swallowed_up {
        return true;
    }
    let trigger = match event {
        MouseEvent::Button { button, down: true } => trigger_logic::trigger_button(button),
        MouseEvent::Button { down: false, .. } => None,
        MouseEvent::Wheel { up: true } => Some(MouseButtonTrigger::WheelUp),
        MouseEvent::Wheel { up: false } => Some(MouseButtonTrigger::WheelDown),
    };
    if CAPTURING.load(Ordering::SeqCst) {
        // 入力待ち受け: 中央・横のボタンと、修飾キーつきのホイールを捕まえる。左右のボタンと
        // 修飾キーなしのホイールは、画面を使えるように通す。
        let Some(trigger) = trigger else {
            return false;
        };
        if trigger.is_wheel() && !capture_holding_modifier() {
            return false;
        }
        if let MouseEvent::Button { button, .. } = event {
            with_state(|s| s.pending_buttons.insert(trigger_logic::button_slot(button)));
        }
        capture_feed(CaptureInput::Mouse(trigger));
        return true;
    }
    if RECORDING.load(Ordering::SeqCst) {
        // 記録: ボタンの押す・離すを覚えて、そのまま通す。きっかけは使わない。
        if let MouseEvent::Button { button, down } = event {
            let (x, y, time_ms) = (mouse.pt.x, mouse.pt.y, mouse.time);
            record_event(if down {
                RecordedEvent::MouseDown { button, x, y, time_ms }
            } else {
                RecordedEvent::MouseUp { button, x, y, time_ms }
            });
        }
        return false;
    }
    let Some(trigger) = trigger else {
        return false;
    };
    let Some((action, held)) = find_mouse_rule(trigger) else {
        return false;
    };
    match event {
        MouseEvent::Button { button, .. } => {
            with_state(|s| s.pending_buttons.insert(trigger_logic::button_slot(button)));
        }
        MouseEvent::Wheel { .. } => {
            // 回した量が 1 段に達するごとに 1 回（高分解能のホイールやタッチパッドは、小さな量を
            // 何度も送る）。達しないあいだも、アプリには渡さない。
            let delta = trigger_logic::wheel_delta(mouse.mouseData);
            if !with_state(|s| s.wheel.feed(delta, mouse.time)).unwrap_or(true) {
                return true;
            }
        }
    }
    log::debug!("キー割り当て: {} を捕まえました", trigger.name());
    dispatch(action, held);
    true
}

/// 文字を打つキーか（修飾キーそのものと、Ctrl・Alt・Win を押しながらのキーは除く）。
unsafe fn is_typing_key(vk: u32) -> bool {
    const MODIFIERS: [u32; 11] = [0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
    if MODIFIERS.contains(&vk) {
        return false;
    }
    // 0x11 = Ctrl、0x12 = Alt、0x5B / 0x5C = Win
    ![0x11, 0x12, 0x5B, 0x5C].iter().any(|key| GetAsyncKeyState(*key) < 0)
}

// ---- キーの入力待ち受け（キー割り当て画面から使う） ----

/// 入力待ち受けの最中か（フックが毎回見るので、ロックを取らずに読めるようにしておく）。
static CAPTURING: AtomicBool = AtomicBool::new(false);

/// 入力待ち受けの最中の状態。
struct CaptureSession {
    id: u32,
    hwnd: isize,
    msg: u32,
    machine: CaptureMachine,
    /// 待ち受けを始める前から押されていたキー。押しっぱなしの繰り返しは、きっかけに使わずに
    /// 握りつぶし、「離した」は通す（アプリは最初の押下を受け取っているので）。
    pressed_before: KeySet,
}

static CAPTURE: Mutex<Option<CaptureSession>> = Mutex::new(None);
/// 捕まえたきっかけ（[`capture_take`] で取り出す）。
static CAPTURE_RESULT: Mutex<Option<String>> = Mutex::new(None);
/// 入力待ち受けの番号（時間切れを確かめるスレッドが、自分の待ち受けかを見分ける）。
static CAPTURE_ID: AtomicU32 = AtomicU32::new(0);
/// 時間切れを確かめる間隔。修飾キーだけのきっかけは、2 回目を待つ時間が過ぎてから、
/// これだけのうちに決まる。
const CAPTURE_TICK_MS: u64 = 50;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// 画面にメッセージを送る。
fn post(hwnd: isize, msg: u32, wparam: usize) {
    unsafe {
        let _ = PostMessageW(
            HWND(hwnd as *mut core::ffi::c_void),
            msg,
            WPARAM(wparam),
            LPARAM(0),
        );
    }
}

/// 入力待ち受けを終える（決まった・取りやめた・時間切れ）。`current` は [`CAPTURE`] の中身で、
/// ロックを取ったまま呼ぶ（終えるのと、次の [`capture_start`] が入れ違わないように）。
/// `hwnd` へメッセージを 1 回だけ送る（待ち受けを取り出すので、2 回は来ない）。
fn finish_capture(current: &mut Option<CaptureSession>, result: Option<String>) {
    let Some(session) = current.take() else {
        return;
    };
    let available = result.is_some();
    match &result {
        Some(text) => log::debug!("入力待ち受け: {text} を捕まえました"),
        None => log::debug!("入力待ち受け: 取りやめました"),
    }
    *lock(&CAPTURE_RESULT) = result;
    CAPTURING.store(false, Ordering::SeqCst);
    reset_transient();
    post(session.hwnd, session.msg, usize::from(available));
}

/// 入力待ち受けに出来事を渡し、決まったら終える。
fn capture_feed(input: CaptureInput) {
    let mut guard = lock(&CAPTURE);
    // 時刻はロックを取ってから読む（時間を測るスレッドとフックで、時刻の順が入れ替わらないように）。
    let now = unsafe { GetTickCount() };
    let Some(session) = guard.as_mut() else {
        return;
    };
    if let CaptureStatus::Finished(result) = session.machine.feed(input, now) {
        finish_capture(&mut guard, result.map(|t| t.format()));
    }
}

/// 待ち受けを始める前から押されていたキーの出来事か。押下（押しっぱなしの繰り返し）なら真を返す。
/// 「離した」なら覚えから外して真を返す。
fn capture_pressed_before(vk: u32, down: bool) -> bool {
    let mut guard = lock(&CAPTURE);
    let Some(session) = guard.as_mut() else {
        return false;
    };
    if down {
        session.pressed_before.contains(vk)
    } else {
        session.pressed_before.take(vk)
    }
}

/// 入力待ち受けで、修飾キーが押されているか（ホイールを捕まえるかどうか）。待ち受けの間は
/// キーを握りつぶすので、Windows のキーの状態ではなく、待ち受けが覚えている状態を使う。
fn capture_holding_modifier() -> bool {
    lock(&CAPTURE).as_ref().is_some_and(|s| s.machine.holding_modifier())
}

/// キーの入力待ち受けを始める。次に押された「きっかけ」（キーの組み合わせ・修飾キーだけ・
/// 修飾キーの 2 回押し・マウスの中ボタンやサイドボタン・修飾キーつきのホイール）を 1 つ捕まえ、
/// 元のアプリには届けずに握りつぶして、`hwnd` へメッセージ `msg` を送る（`wParam` は、捕まえたら
/// 1、取りやめたら 0）。結果は [`capture_take`] で取り出す。`Esc`・15 秒の無操作・
/// [`capture_cancel`] で取りやめる（取りやめたときも `msg` を送り、結果は `None`）。
/// `distinguish_sides` が真なら、左右を区別して書く（`RCtrl+A`）。偽なら、組み合わせでは左右を
/// 区別しない（`Ctrl+A`）。
///
/// 修飾キーだけを押して離したときは、2 回押しかどうかを見るため、0.45 秒待ってから決まる。
/// 何も押されない間も時間で決まるよう、待ち受けの間だけ小さなスレッドが 50ms ごとに確かめる。
/// 待ち受けの最中は、キー割り当て・値貼り付け・履歴の一覧を出すキーは効かない。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn capture_start(hwnd: isize, msg: u32, distinguish_sides: bool) {
    let id = CAPTURE_ID.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    // いま押されているキー（ボタンを押すのに使った Enter や、押したままの Ctrl など）。
    // マウスのボタン（0x01〜0x06）と、「離した」が届かないキーは除く。
    let mut pressed_before = KeySet::default();
    for vk in 0x07..=0xFEu32 {
        if !trigger_logic::no_key_up(vk) && is_down(VIRTUAL_KEY(vk as u16)) {
            pressed_before.insert(vk);
        }
    }
    let mut machine = CaptureMachine::new(distinguish_sides, unsafe { GetTickCount() });
    // 押したままの修飾キーは、そのままキーを押せば修飾キーつきのきっかけになるよう知らせる。
    machine.seed_held(held_mods());
    let previous = {
        let mut guard = lock(&CAPTURE);
        let previous = guard.take();
        *guard = Some(CaptureSession {
            id,
            hwnd,
            msg,
            machine,
            pressed_before,
        });
        *lock(&CAPTURE_RESULT) = None;
        CAPTURING.store(true, Ordering::SeqCst);
        previous
    };
    if let Some(previous) = previous {
        // 前の待ち受けは取りやめにする（その画面には「取りやめた」を知らせる）。
        post(previous.hwnd, previous.msg, 0);
    }
    reset_transient();
    let spawned = std::thread::Builder::new()
        .name("capture-timer".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(CAPTURE_TICK_MS));
            if !lock(&CAPTURE).as_ref().is_some_and(|s| s.id == id) {
                return;
            }
            capture_feed(CaptureInput::Tick);
        });
    if let Err(e) = spawned {
        // 時間切れは、次にキーを押したときに確かめる。
        log::warn!("入力待ち受けの時間を測るスレッドを作れませんでした: {e}");
    }
}

/// 入力待ち受けを取りやめる（`hwnd` へメッセージを送る。結果は `None`）。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn capture_cancel() {
    finish_capture(&mut lock(&CAPTURE), None);
}

/// 捕まえたきっかけを、設定の書き方（[`crate::hotkey_rules::Trigger::format`]）で取り出す。
/// 取り出すと空になる。取りやめたときや、まだ無いときは `None`。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn capture_take() -> Option<String> {
    lock(&CAPTURE_RESULT).take()
}

/// 入力待ち受けの最中か。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn is_capturing() -> bool {
    CAPTURING.load(Ordering::SeqCst)
}

// ---- 操作の記録（キー割り当て画面から使う） ----

/// 記録の最中か（フックが毎回見るので、ロックを取らずに読めるようにしておく）。
static RECORDING: AtomicBool = AtomicBool::new(false);

/// 記録の中身。
struct Recorder {
    id: u32,
    hwnd: isize,
    msg: u32,
    /// 始めた時刻（`GetTickCount`）。
    started: u32,
    /// まだ記録しているか（`Pause` や時間切れで終わっても、[`record_stop`] までは中身を残す）。
    active: bool,
    events: Vec<RecordedEvent>,
}

static RECORD: Mutex<Option<Recorder>> = Mutex::new(None);
static RECORD_ID: AtomicU32 = AtomicU32::new(0);
/// 記録の長さと、出来事の数の上限。
const RECORD_LIMIT_MS: u32 = 120_000;
const RECORD_LIMIT_EVENTS: usize = 5000;
/// 記録を止めるキー（Pause）。
const VK_PAUSE: u32 = 0x13;

/// 記録を自動で終える（`Pause`・時間切れ・数の上限）。`hwnd` へメッセージを 1 回だけ送る
/// （`active` が真のときだけ呼ぶので、2 回は来ない）。
fn auto_stop_recording(rec: &mut Recorder, reason: &str) {
    rec.active = false;
    RECORDING.store(false, Ordering::SeqCst);
    reset_transient();
    log::debug!("操作の記録: {reason}ので終えました（{} 件）", rec.events.len());
    post(rec.hwnd, rec.msg, 1);
}

/// 記録に出来事を足す（上限や時間切れなら終える）。
fn record_event(event: RecordedEvent) {
    let mut guard = lock(&RECORD);
    let Some(rec) = guard.as_mut().filter(|r| r.active) else {
        return;
    };
    if unsafe { GetTickCount() }.wrapping_sub(rec.started) >= RECORD_LIMIT_MS {
        auto_stop_recording(rec, "時間切れな");
        return;
    }
    rec.events.push(event);
    if rec.events.len() >= RECORD_LIMIT_EVENTS {
        auto_stop_recording(rec, "数が上限に達した");
    }
}

/// `Pause` キーで記録を終える。
fn record_pause() {
    let mut guard = lock(&RECORD);
    if let Some(rec) = guard.as_mut().filter(|r| r.active) {
        auto_stop_recording(rec, "Pause キーが押された");
    }
}

/// 操作の記録を始める。押されたキーとマウスのボタンを、そのまま元のアプリにも届けながら
/// 覚える。`Pause` キー・120 秒・5000 件・[`record_stop`] で終わる（`Pause` や時間切れ・上限で
/// 終わったときは、`hwnd` へメッセージ `msg` を 1 回送る。`wParam` は 1）。
///
/// 記録の最中は、キー割り当て・値貼り付け・履歴の一覧を出すキーは効かない（割り当てたキーも、
/// そのまま記録できるように）。履歴の一覧を出していれば、一覧へのキーは今までどおり渡す。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn record_start(hwnd: isize, msg: u32) {
    let id = RECORD_ID.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    *lock(&RECORD) = Some(Recorder {
        id,
        hwnd,
        msg,
        started: unsafe { GetTickCount() },
        active: true,
        events: Vec::with_capacity(1024),
    });
    RECORDING.store(true, Ordering::SeqCst);
    reset_transient();
    // 何も操作しない間も 120 秒で終わるよう、記録の間だけ小さなスレッドが確かめる。
    let spawned = std::thread::Builder::new()
        .name("record-timer".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let mut guard = lock(&RECORD);
            let Some(rec) = guard.as_mut().filter(|r| r.id == id && r.active) else {
                return;
            };
            if unsafe { GetTickCount() }.wrapping_sub(rec.started) >= RECORD_LIMIT_MS {
                auto_stop_recording(rec, "時間切れな");
                return;
            }
        });
    if let Err(e) = spawned {
        log::warn!("操作の記録の時間を測るスレッドを作れませんでした: {e}");
    }
}

/// 操作の記録を終え、覚えた出来事を返す（`Pause` キー自身は含めない）。`Pause` などで
/// すでに終わっていたときも、覚えた出来事を返す。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn record_stop() -> Vec<RecordedEvent> {
    let rec = lock(&RECORD).take();
    if RECORDING.swap(false, Ordering::SeqCst) {
        reset_transient();
    }
    rec.map(|r| r.events).unwrap_or_default()
}

/// 操作を記録している最中か。
#[allow(dead_code)] // キー割り当て画面から使う
pub fn is_recording() -> bool {
    RECORDING.load(Ordering::SeqCst)
}

// ---- キーボードフック ----

/// 低レベルキーボードフックのコールバック。
unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // code が負のときは処理せず次のフックへ渡す（Win32 の規約）。
    if code >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if handle_key(wparam.0 as u32, kb) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// キーの出来事を扱う。握りつぶすなら真。
///
/// 順番:
/// 1. 置き換え中のキーの繰り返しと「離した」（押したものは、何があっても離す）。
/// 2. 入力待ち受け（利用者のキーを握りつぶす）。
/// 3. 押下を握りつぶしたキーの「離した」。
/// 4. 記録（`Pause` 以外は通しながら覚える。記録の間は、ここから先のきっかけを使わない）。
/// 5. 実行中のマクロを `Esc` で止める。
/// 6. 修飾キーの置き換え、入力モードの印、2 回押し・修飾キーだけの判定。
/// 7. 履歴の一覧へのキー。
/// 8. 値貼り付け・履歴の一覧を出すキー・キー割り当て・キーの置き換え・文字の入力。
unsafe fn handle_key(message: u32, kb: &KBDLLHOOKSTRUCT) -> bool {
    let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
    let is_self = kb.dwExtraInfo == sendinput::EXTRA_INFO_SIGNATURE;

    // 利用者が修飾キーを実際に離した・押し直したら、「アプリが離した」の印を消す
    // （ここからは GetAsyncKeyState が正しい状態を表す）。PowerToys や AutoHotkey で
    // キーを入れ替えている人は、修飾キーが注入された入力として届くので、注入でも消す
    // （このアプリ自身が送ったものだけは除く）。
    if !is_self {
        let bit = modifier_bit(kb.vkCode);
        if bit != 0 {
            let key_down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
            if key_down && !injected && released_by_us_repeat(bit) {
                // 押したままの修飾キーの繰り返し（マウスのきっかけでは、修飾キー自身が繰り返す）。
                // 通すと、動作の途中でアプリが離した修飾キーが押し直されてしまう。印は残し、
                // 動作のあとで押し直す（[`repress_released_modifiers`]）。
                return true;
            }
            RELEASED_BY_US.fetch_and(!bit, Ordering::SeqCst);
        }
    }

    // 自分が送った入力・注入入力は対象外。
    if injected || is_self {
        return false;
    }
    let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
    if !down && !matches!(message, WM_KEYUP | WM_SYSKEYUP) {
        return false;
    }
    let raw_vk = kb.vkCode;
    // 半角/全角は 0xF3 と 0xF4 が入れ替わって届くので、きっかけと比べる前にそろえる。
    let vk = remap_logic::canonical_vk(raw_vk);
    with_state(HookState::sync);

    // 1. 置き換え中のキー。
    if down {
        match with_state(|s| s.remaps.repeat(raw_vk, kb.time)).flatten() {
            Some((to, RemapPhase::Repeat)) => {
                send_remap(&to, RemapPhase::Repeat);
                return true;
            }
            // 「離した」を見逃していた。離してから、新しく押されたものとして扱う。
            Some((to, phase)) => send_remap(&to, phase),
            None => {}
        }
    } else if let Some(to) = with_state(|s| s.remaps.release(raw_vk)).flatten() {
        send_remap(&to, RemapPhase::Up);
        return true;
    }

    // 2. 入力待ち受け: 利用者のキーはすべて握りつぶす。ただし、待ち受けを始める前から押されて
    // いたキーの「離した」は通す（握りつぶすと、アプリからは押されたままに見える）。
    if CAPTURING.load(Ordering::SeqCst) {
        if capture_pressed_before(raw_vk, down) {
            // 始める前から押されていたキー。繰り返しはきっかけに使わずに握りつぶし、「離した」は
            // 通す（修飾キーなら、離したことを待ち受けに知らせる）。
            if !down {
                capture_feed(CaptureInput::Key { vk: raw_vk, down });
            }
            return down;
        }
        capture_feed(CaptureInput::Key { vk: raw_vk, down });
        if down {
            with_state(|s| s.pending_ups.insert(raw_vk, kb.time));
            return true;
        }
        let ours = with_state(|s| s.pending_ups.take(raw_vk)).unwrap_or(false);
        if ours {
            let _ = ACTIVE_VK.compare_exchange(raw_vk, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
        return ours;
    }

    // 3. 押下を握りつぶしたキーの、押しっぱなしの繰り返しと「離した」も握りつぶす（繰り返しを
    // 通すと、Windows からは押されているのに「離した」は握りつぶすので、押されたままになる）。
    if down {
        if with_state(|s| s.pending_ups.repeat(raw_vk, kb.time)).unwrap_or(false) {
            return true;
        }
    } else if with_state(|s| s.pending_ups.take(raw_vk)).unwrap_or(false) {
        let _ = ACTIVE_VK.compare_exchange(raw_vk, 0, Ordering::SeqCst, Ordering::SeqCst);
        return true;
    }

    // 4. 記録: Pause で終える。それ以外は覚えて通す。
    let recording = RECORDING.load(Ordering::SeqCst);
    if recording {
        if raw_vk == VK_PAUSE {
            if down {
                record_pause();
                with_state(|s| s.pending_ups.insert(raw_vk, kb.time));
            }
            return true;
        }
        let time_ms = kb.time;
        record_event(if down {
            RecordedEvent::KeyDown { vk, time_ms }
        } else {
            RecordedEvent::KeyUp { vk, time_ms }
        });
    }
    let triggers = !recording;

    // 5. 実行中のマクロを Esc で止める（Esc はアプリに届けない）。マクロが修飾キーを押している
    // ことがあるので、修飾キーの状態は見ない。
    if triggers && down && raw_vk == 0x1B && actions::macro_running() {
        log::debug!("マクロ: Esc で止めます");
        actions::cancel_macro();
        with_state(|s| {
            s.pending_ups.insert(raw_vk, kb.time);
            s.alone.reset();
            s.typed.clear();
        });
        return true;
    }

    // 6. 修飾キーの置き換え（押した時点で置き換える）。
    let is_modifier = remap_logic::is_modifier_vk(raw_vk);
    if triggers && down && is_modifier {
        if let Some(Action::RemapKey { to }) = find_alone_rule(raw_vk, true) {
            with_state(|s| {
                s.remaps.start(raw_vk, to, kb.time);
                // 置き換えた修飾キーは、修飾キーだけの判定では、ほかのキーとして数える。
                s.alone.on_key(0, true, false);
                s.typed.clear();
            });
            send_remap(&to, RemapPhase::Down);
            log::debug!(
                "キーの置き換え: {} -> {}",
                remap_logic::modifier_name(raw_vk).unwrap_or("?"),
                to.format()
            );
            return true;
        }
    }

    // 文字を打ち始めたら、入力モードの小さな印を出す（Ctrl+C のようなショートカットや、
    // Shift などの修飾キーだけでは出さない）。
    if down && is_typing_key(raw_vk) {
        crate::ime_indicator::note_key();
    }
    if triggers {
        // Ctrl などの 2 回押しで、クリップボードの履歴の一覧を出す（キーはそのまま通す）。
        let history_double = history_double_tap();
        if let Some(key) = history_double {
            let interval = HISTORY_DOUBLE_TAP_MS.load(Ordering::SeqCst);
            let fired =
                DOUBLE_TAP.with(|d| d.borrow_mut().on_key(key, raw_vk, down, kb.time, interval));
            if fired {
                log::debug!("クリップボードの履歴: 2 回押しを捕まえました");
                dispatch(Action::ClipboardHistory, Hotkey::unpack(0));
            }
        }
        // キー割り当ての 2 回押し（キーはそのまま通す）。履歴の 2 回押しと同じ修飾キーなら、
        // 履歴のほうを使う。
        for key in [Modifier::Ctrl, Modifier::Shift, Modifier::Alt] {
            if !has_double_rule(key) {
                continue;
            }
            let fired = with_state(|s| {
                s.doubles[trigger_logic::double_index(key)]
                    .on_key(key, raw_vk, down, kb.time, RULE_DOUBLE_TAP_MS)
            })
            .unwrap_or(false);
            if fired && history_double != Some(key) {
                if let Some(action) = find_double_rule(key) {
                    log::debug!("キー割り当て: 2 回押しを捕まえました");
                    dispatch(action, Hotkey::NONE);
                }
            }
        }
        // 修飾キーだけを押して離した（キーはそのまま通す。Alt・Win は下で扱う）。
        // アプリが「離した」を送ったが利用者はまだ押している修飾キーも、押されているものとして数える。
        let others = is_modifier && down && {
            let mut held = held_mods();
            held.set(raw_vk, false);
            held.any() || released_by_us_bits() & !modifier_bit(raw_vk) != 0
        };
        let alone = with_state(|s| s.alone.on_key(raw_vk, down, others)).flatten();
        if let Some(alone_vk) = alone {
            if !crate::history_window::is_open() {
                if let Some(action) = find_alone_rule(alone_vk, false) {
                    log::debug!(
                        "キー割り当て: {}（単独）を捕まえました",
                        remap_logic::modifier_name(alone_vk).unwrap_or("?")
                    );
                    dispatch(action, Hotkey::NONE);
                    if matches!(
                        trigger_logic::modifier_kind_bit(alone_vk),
                        trigger_logic::MOD_ALT | trigger_logic::MOD_WIN
                    ) {
                        // そのまま離すと、メニューやスタートが開く。何も割り当てられていないキーを
                        // 挟んでから離し直す。
                        sendinput::release_with_mask(raw_vk);
                        return true;
                    }
                }
            }
        }
    }

    // 7. 履歴の一覧を出している間のキーは、一覧に渡す（元のアプリには届けない）。一覧を出すキー
    // そのものは、下で「閉じる」として扱うので渡さない。
    // キー割り当ての「履歴の一覧」のキーも同じ（もう一度押すと閉じる）。
    let is_history_key = triggers
        && (history_hotkey().is_some_and(|h| raw_vk == h.vk && modifiers_match(&h))
            || (down
                && crate::history_window::is_open()
                && matches!(find_rule(vk), Some((Action::ClipboardHistory, _)))));
    if !is_history_key && crate::history_window::hook_key(raw_vk, down) {
        with_state(|s| s.typed.clear());
        return true;
    }

    // 8. キーを押した・離した。
    if down {
        // リマップ中のキーの押しっぱなし（オートリピート）は、修飾キーの
        // 状態にかかわらず離すまで握りつぶす（再送もしない）。
        if raw_vk != 0 && raw_vk == ACTIVE_VK.load(Ordering::SeqCst) {
            let last = ACTIVE_TIME.swap(kb.time, Ordering::SeqCst);
            if kb.time.wrapping_sub(last) < ACTIVE_STALE_MS {
                return true;
            }
            // 「離した」を見逃していた。新しく押されたものとして扱う。
            ACTIVE_VK.store(0, Ordering::SeqCst);
        }
        if !triggers {
            return false;
        }
        let hotkey = hotkey();
        // 対象アプリかつ ON かつ修飾キーが一致するときだけリマップする。
        if raw_vk == hotkey.vk && modifiers_match(&hotkey) {
            if is_enabled() && is_target_foreground() {
                set_active(raw_vk, kb.time);
                with_state(|s| s.typed.clear());
                sendinput::send_paste_values(&hotkey);
                log::debug!("{} -> Ctrl+Shift+V を送りました", hotkey.format());
                return true;
            }
            // リマップしなかった理由を記録に残す（「効かない」ときの調査用）。
            // 記録が OFF のときはプロセス名を調べる手間もかけない。
            if log::log_enabled!(log::Level::Debug) {
                if is_enabled() {
                    log::debug!(
                        "{} はそのまま通しました（前面のアプリ {} は対象外）",
                        hotkey.format(),
                        excel_check::foreground_process_name().unwrap_or_else(|| "不明".into())
                    );
                } else {
                    log::debug!("{} はそのまま通しました（OFF のため）", hotkey.format());
                }
            }
        }
        // クリップボードの履歴の一覧を出すキー（キー割り当ての ON/OFF にかかわらず効く）。
        if let Some(history) = history_hotkey() {
            if raw_vk == history.vk && modifiers_match(&history) {
                set_active(raw_vk, kb.time);
                log::debug!("クリップボードの履歴: {} を捕まえました", history.format());
                dispatch(Action::ClipboardHistory, history);
                return true;
            }
        }
        // キー割り当て。実行は別のスレッドに頼み、ここではすぐに戻る。
        if let Some((action, rule_hotkey)) = find_rule(vk) {
            set_active(raw_vk, kb.time);
            log::debug!("キー割り当て: {} を捕まえました", rule_hotkey.format());
            dispatch(action, rule_hotkey);
            return true;
        }
        if is_modifier {
            return false;
        }
        // キーの置き換え（修飾キー以外）。押したキーは握りつぶし、代わりのキーを押す。
        if let Some(to) = find_remap_key(vk) {
            with_state(|s| s.typed.clear());
            if trigger_logic::no_key_up(raw_vk) {
                // 「離した」が届かないキー（英数など）は、追いかけずに、押して離すのを 1 回送る
                // （押したままにすると、離す時が来ない）。
                send_remap(&to, RemapPhase::Down);
                send_remap(&to, RemapPhase::Up);
            } else {
                with_state(|s| s.remaps.start(raw_vk, to, kb.time));
                send_remap(&to, RemapPhase::Down);
            }
            log::debug!(
                "キーの置き換え: {} -> {}",
                remap_logic::key_name(vk).unwrap_or("?"),
                to.format()
            );
            return true;
        }
        // 文字の入力のきっかけ。
        if HAS_TYPED.load(Ordering::SeqCst) && rules_enabled() {
            return typed_key_down(raw_vk, kb.scanCode, kb.time);
        }
        return false;
    }
    // 押下を握りつぶしていた場合は、対応する解放も握りつぶす。
    raw_vk != 0
        && ACTIVE_VK
            .compare_exchange(raw_vk, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

// ---- 文字の入力のきっかけ ----
//
// フックに届くのはキーなので、押されたキーを、前面のウィンドウのキー配置で文字に直して覚える
// （`ToUnicodeEx`）。そのため、次のときは正しく見られない。
// - IME で日本語を入力しているとき（変換中の文字はフックからは見えない）。入力モードの監視が
//   日本語の入力モードだと知らせている間は、覚えずに捨てる。監視は 100ms ごとなので、切り替えた
//   直後の数文字は見分けられないことがある。監視を使っていない（入力モードの表示もアプリごとの
//   入力モードも OFF の）ときは、英数として扱う。
// - デッドキー（アクセント記号を付けるキー）を使う配置では、組み合わせてできる文字ではなく、
//   次に押したキーだけの文字として覚える。AltGr（右 Alt）で打つ文字は覚えない。
// - CapsLock の状態は、フックのスレッドから見える状態を使う（ずれることがある）。
// - 置き換えたキーや、ほかのアプリが送った文字は覚えない。
// - 管理者として動くアプリが前面にあると、そもそもキーがフックに届かない。

/// 押されたキーを文字にする（文字にならないキーは `None`）。
unsafe fn key_to_char(vk: u32, scan: u32, foreground: HWND) -> Option<char> {
    let mut state = [0u8; 256];
    if is_down(VK_SHIFT) {
        state[0x10] = 0x80;
        state[0xA0] = 0x80;
    }
    // CapsLock がオンか（下位ビット）。
    if GetKeyState(0x14) & 1 != 0 {
        state[0x14] = 0x01;
    }
    let thread = GetWindowThreadProcessId(foreground, None);
    let layout = GetKeyboardLayout(thread);
    let mut buf = [0u16; 8];
    // 0x4: キーボードの状態（デッドキーの途中など）を変えない（Windows 10 1607 以降）。
    let count = ToUnicodeEx(vk, scan, &state, &mut buf, 0x4, layout);
    if count != 1 && count != 2 {
        return None;
    }
    char::decode_utf16(buf[..count as usize].iter().copied())
        .next()
        .and_then(Result::ok)
        .filter(|c| !c.is_control())
}

/// 文字の入力のきっかけを調べる（キーを押したとき）。握りつぶすなら真（区切りのキーで決まった
/// とき）。
unsafe fn typed_key_down(vk: u32, scan: u32, time: u32) -> bool {
    // マクロの実行中は、入力位置が打った文字のすぐ後ろとは限らないので、きっかけにしない
    // （消す文字数が合わない）。区切りのキーも握りつぶさない。
    if actions::macro_running() {
        with_state(|s| s.typed.clear());
        return false;
    }
    let foreground = GetForegroundWindow();
    // ウィンドウが変わったら、前のウィンドウで打った文字は捨てる。
    with_state(|s| {
        if s.typed_window != foreground.0 as isize {
            s.typed_window = foreground.0 as isize;
            s.typed.clear();
        }
    });
    if crate::ime_indicator::japanese_input_active() {
        with_state(|s| s.typed.clear());
        return false;
    }
    // Ctrl・Alt・Win を押しながらのキーはショートカットなので、そこで区切る。
    if is_down(VK_CONTROL) || is_down(VK_MENU) || is_down(VK_LWIN) || is_down(VK_RWIN) {
        with_state(|s| s.typed.clear());
        return false;
    }
    match vk {
        // Backspace は最後の 1 文字を消す。
        0x08 => {
            with_state(|s| s.typed.backspace());
            return false;
        }
        // Space・Enter・Tab は区切り。`TypedEnd:` が当てはまれば、握りつぶして実行を頼む。
        // Space は、当てはまらなければ文字として覚える。
        0x20 | 0x0D | 0x09 => {
            if fire_typed(true, Some(vk), time) {
                return true;
            }
            if vk != 0x20 {
                with_state(|s| s.typed.clear());
                return false;
            }
        }
        // Esc・矢印・Home・End・PageUp・PageDown・Delete は、入力位置が変わるので捨てる。
        0x1B | 0x21..=0x28 | 0x2E => {
            with_state(|s| s.typed.clear());
            return false;
        }
        _ => {}
    }
    let Some(c) = key_to_char(vk, scan, foreground) else {
        return false;
    };
    with_state(|s| s.typed.push(c));
    fire_typed(false, None, time);
    false
}

/// 打った文字の終わりが、文字の入力のきっかけに当てはまれば実行を頼む。`terminator` は区切りの
/// キー（`TypedEnd:` を調べるとき）、`time` はそのキーが届いた時刻。当てはまったら真。
fn fire_typed(on_terminator: bool, terminator: Option<u32>, time: u32) -> bool {
    let found = with_rules(|c| {
        if on_terminator && !c.table.has_typed_end() {
            return None;
        }
        let mut foreground = Foreground::default();
        let entry = with_state(|s| {
            s.typed.matches(c.table.typed(), on_terminator, |entry| {
                foreground.applies(&c.rules[c.table.typed_rule(entry)])
            })
        })
        .flatten()?;
        let erase = c.table.typed()[entry].0.chars().count();
        Some((c.rules[c.table.typed_rule(entry)].action.clone(), erase))
    })
    .flatten();
    let Some((action, erase)) = found else {
        return false;
    };
    with_state(|s| {
        s.typed.clear();
        if let Some(vk) = terminator {
            // 区切りのキーは握りつぶしたので、その「離した」も握りつぶす。
            s.pending_ups.insert(vk, time);
        }
    });
    // 打ち直す区切りのキー（Shift を押していれば Shift つき）。
    let resend = terminator.map(|vk| Hotkey {
        vk,
        shift: is_down(VK_SHIFT),
        ..Hotkey::NONE
    });
    log::debug!("キー割り当て: 文字の入力（{erase} 文字）を捕まえました");
    actions::dispatch_typed(action, erase, resend);
    true
}
