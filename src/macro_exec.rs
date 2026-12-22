//! マクロ（キー割り当ての動作「マクロ」）を実行する。
//!
//! 手順（[`Step`]）の意味と検証は [`crate::macros`] にある。ここでは、キー割り当ての実行スレッド
//! （[`crate::actions`]）の中で、手順を 1 つずつ実行する。
//!
//! - くり返しは展開せず、[`macros::StepWalker`] で入れ子のまま進める。実行した手順の数は
//!   [`macros::MAX_EXPANDED_STEPS`] まで、かかった時間は [`macros::RUN_TIME_LIMIT_MS`] までに抑える。
//! - 待つ間（「待つ」・押したままにする間・クリックの間）も、実行スレッドのメッセージを処理し続ける
//!   （クリップボードの持ち主のウィンドウや、履歴の一覧を止めないため）。
//! - キーボードフックが `Esc` を見たら [`cancel`] を呼ぶ。手順の間と待つ間に確かめ、すぐに止める。
//!   止めるときも、押したままのキーやボタンは必ず離す（押す手順の中で、離すまでを終えてから戻る）。
//! - 前面のアプリが応答しないときは、少し待っても応答しなければ止める。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::macros::{self, MoveMode, Step};
use crate::remap_logic::{self, Hotkey};
use crate::{actions, hotkey_rules, ime_indicator, mouse_input, sendinput};

/// マクロを実行している最中か（2 つ同時には実行しない）。
static RUNNING: AtomicBool = AtomicBool::new(false);
/// 止めるよう頼まれたか（[`cancel`]）。
static CANCEL: AtomicBool = AtomicBool::new(false);

/// 試しに実行するとき、始めるまでの待ち時間（入力先のアプリを選んでもらう）。
pub const TEST_DELAY: Duration = Duration::from_secs(2);
/// 前面のアプリが応答しないとき、動き出すのを待つ上限。
const HUNG_WAIT: Duration = Duration::from_secs(5);
/// 応答しないアプリを待つ間に、確かめ直す間隔（ミリ秒）。
const HUNG_RECHECK_MS: u32 = 200;
/// これより長くかかったら、終わったときに「完了」と知らせる。
const NOTIFY_DONE_AFTER: Duration = Duration::from_secs(2);

/// 実行中のマクロを止める。すぐに戻る（キーボードフックから呼んでよい）。
pub fn cancel() {
    if RUNNING.load(Ordering::SeqCst) {
        CANCEL.store(true, Ordering::SeqCst);
    }
}

/// マクロを実行している最中か。
pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// 途中で止めた理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// 利用者が止めた（`Esc`）。
    Cancelled,
    /// かかった時間が上限を超えた。
    TimeUp,
    /// 前面のアプリが応答しない。
    Hung,
    /// 実行した手順の数が上限を超えた。
    TooManySteps,
    /// テスト実行で、始める時に前面がこのアプリ自身の画面だった（入力が編集画面に届いてしまう）。
    OwnWindow,
}

impl Stop {
    /// ログに書く説明。
    fn reason(self) -> &'static str {
        match self {
            Stop::Cancelled => "止める操作をされました",
            Stop::TimeUp => "時間の上限を超えました",
            Stop::Hung => "前面のアプリが応答しません",
            Stop::TooManySteps => "実行する手順の数の上限を超えました",
            Stop::OwnWindow => "前面がこのアプリの画面のため、始めませんでした（入力先を選んでから待つ）",
        }
    }

    /// 画面に出すお知らせ。
    fn notice(self) -> &'static str {
        match self {
            Stop::Cancelled | Stop::TooManySteps => "マクロを中止しました",
            Stop::TimeUp => "時間の上限を超えたので中止しました",
            Stop::Hung => "アプリが応答しないので中止しました",
            Stop::OwnWindow => "入力先がないので始めませんでした",
        }
    }
}

type Flow = Result<(), Stop>;

/// キー割り当てから、マクロを実行する。`held` は、きっかけのキーで押されたままの修飾キー。
/// 実行の前に離す（押し直しは、ほかの動作と同じく実行スレッドが動作のあとで行う）。
pub unsafe fn run(steps: &[Step], held: &Hotkey) {
    run_with_delay(steps, held, Duration::ZERO);
}

/// キー割り当て画面の「テスト実行」: [`TEST_DELAY`] だけ待ってから実行する（待つ間も止められる）。
pub unsafe fn run_test(steps: &[Step]) {
    run_with_delay(steps, &Hotkey::NONE, TEST_DELAY);
}

unsafe fn run_with_delay(steps: &[Step], held: &Hotkey, delay: Duration) {
    sendinput::release_modifiers(held);
    // 設定の読み込みや画面で検証済みのはずだが、念のため（中身の無いくり返しなどで止まらないように）。
    if let Err(e) = macros::validate_steps(steps) {
        log::warn!("マクロ: 手順に誤りがあるため実行しません: {e}");
        ime_indicator::notify("マクロの手順に誤りがあります");
        return;
    }
    // 止める頼みを消してから「実行中」にする（逆だと、その間の頼みを消してしまう）。
    CANCEL.store(false, Ordering::SeqCst);
    if RUNNING.swap(true, Ordering::SeqCst) {
        log::warn!("マクロ: ほかのマクロを実行しているため、実行しません");
        return;
    }
    let started = Instant::now();
    let mut runner = Runner {
        deadline: started + delay + Duration::from_millis(macros::RUN_TIME_LIMIT_MS),
        saved_cursor: None,
    };
    let result = runner
        .wait_ms(delay.as_millis() as u32)
        .and_then(|()| {
            // テスト実行で、入力先を選ばずに待つと、手順の入力が編集画面そのものに届いてしまう
            // （Enter でボタンが押される、文字が画面のショートカットになる など）。そのときは始めない。
            if !delay.is_zero() && actions::foreground_is_own() {
                Err(Stop::OwnWindow)
            } else {
                Ok(())
            }
        })
        .and_then(|()| runner.run_all(steps));
    RUNNING.store(false, Ordering::SeqCst);
    CANCEL.store(false, Ordering::SeqCst);

    let elapsed = started.elapsed();
    match result {
        Ok(count) => {
            log::info!(
                "マクロを実行しました（{count} 手順、{} 秒）",
                macros::format_seconds(elapsed.as_millis() as u64)
            );
            if elapsed > NOTIFY_DONE_AFTER + delay {
                ime_indicator::notify("マクロが終わりました");
            }
        }
        Err(stop) => {
            log::info!(
                "マクロを途中で止めました（{}。{} 秒）",
                stop.reason(),
                macros::format_seconds(elapsed.as_millis() as u64)
            );
            ime_indicator::notify(stop.notice());
        }
    }
}

/// 1 回の実行の状態。
struct Runner {
    /// これを過ぎたら止める。
    deadline: Instant,
    /// 「マウスの位置を覚える」で覚えた位置。
    saved_cursor: Option<(i32, i32)>,
}

impl Runner {
    /// 手順を順に実行する。実行した手順の数を返す。
    unsafe fn run_all(&mut self, steps: &[Step]) -> Result<usize, Stop> {
        let mut walker = macros::StepWalker::new();
        let mut count = 0usize;
        while let Some(index) = walker.next(steps) {
            self.check()?;
            count += 1;
            if count > macros::MAX_EXPANDED_STEPS {
                return Err(Stop::TooManySteps);
            }
            let step = &steps[index];
            log::debug!("マクロ: 手順 {}: {}", index + 1, macros::describe_step(step));
            self.step(step)?;
        }
        Ok(count)
    }

    /// 止めるよう頼まれていないか、時間の上限を過ぎていないか。
    fn check(&self) -> Flow {
        if CANCEL.load(Ordering::SeqCst) {
            Err(Stop::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Stop::TimeUp)
        } else {
            Ok(())
        }
    }

    /// メッセージを処理しながら待つ。止めるよう頼まれたら、すぐに戻る。
    unsafe fn wait_ms(&self, ms: u32) -> Flow {
        self.check()?;
        if ms == 0 {
            return Ok(());
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        let duration = Duration::from_millis(u64::from(ms)).min(remaining);
        actions::pump_messages_until(duration, || CANCEL.load(Ordering::SeqCst));
        self.check()
    }

    /// 前面のアプリが応答するのを待つ（入力を送る手順の前）。[`HUNG_WAIT`] たっても応答しなければ止める。
    unsafe fn wait_responsive(&self) -> Flow {
        if !actions::foreground_is_hung() {
            return Ok(());
        }
        log::debug!("マクロ: 前面のアプリが応答しないため、待ちます");
        let since = Instant::now();
        while since.elapsed() < HUNG_WAIT {
            self.wait_ms(HUNG_RECHECK_MS)?;
            if !actions::foreground_is_hung() {
                return Ok(());
            }
        }
        Err(Stop::Hung)
    }

    /// 手順 1 つを実行する。
    unsafe fn step(&mut self, step: &Step) -> Flow {
        match step {
            Step::Key { hotkey, hold_ms } => {
                self.wait_responsive()?;
                self.press_key(hotkey, *hold_ms)
            }
            Step::Text { text, paste } => {
                self.wait_responsive()?;
                let text = hotkey_rules::expand_placeholders(text, &actions::local_time());
                if *paste {
                    actions::paste_text(&Hotkey::NONE, &text);
                } else {
                    sendinput::send_text(&Hotkey::NONE, &text);
                }
                Ok(())
            }
            Step::Click {
                button,
                count,
                hold_ms,
                mods,
            } => {
                self.wait_responsive()?;
                self.click(*button, *count, *hold_ms, mods)
            }
            Step::Move { mode, x, y } => {
                let origin = if *mode == MoveMode::Window {
                    mouse_input::foreground_window_origin()
                } else {
                    None
                };
                match macros::move_destination(*mode, *x, *y, mouse_input::cursor_pos(), origin) {
                    Some((x, y)) => mouse_input::set_cursor_pos(x, y),
                    None => log::warn!("マクロ: マウスを動かす先が分からないため、動かしません"),
                }
                Ok(())
            }
            Step::Wheel { amount } => {
                self.wait_responsive()?;
                mouse_input::wheel(*amount);
                Ok(())
            }
            Step::Wait { ms } => self.wait_ms(*ms),
            Step::Run { target, args } => {
                actions::run(target, args);
                Ok(())
            }
            Step::Snippet(name) => {
                self.wait_responsive()?;
                actions::paste_snippet(&Hotkey::NONE, name);
                Ok(())
            }
            Step::PastePlain => {
                self.wait_responsive()?;
                actions::paste_plain(&Hotkey::NONE);
                Ok(())
            }
            Step::CursorSave => {
                self.saved_cursor = mouse_input::cursor_pos();
                Ok(())
            }
            Step::CursorRestore => {
                match self.saved_cursor {
                    Some((x, y)) => mouse_input::set_cursor_pos(x, y),
                    None => log::debug!("マクロ: マウスの位置を覚えていないため、戻しません"),
                }
                Ok(())
            }
            // くり返しの印は StepWalker が扱い、ここへは来ない。
            Step::LoopStart { .. } | Step::LoopEnd => Ok(()),
        }
    }

    /// キーの組み合わせを押して離す。`hold_ms` が 0 でなければ、その間押したままにする。
    /// キー本体が修飾キーそのもの（例 `"Ctrl"`）なら、それだけを押す。途中で止めるときも離す。
    unsafe fn press_key(&self, hotkey: &Hotkey, hold_ms: u32) -> Flow {
        let mut vks = mouse_input::modifier_vks(hotkey);
        // 本体と同じ種類の修飾キー（例 `Ctrl+RCtrl`）は、二重に押さない。
        let family = family_of(hotkey.vk);
        vks.retain(|vk| family.is_none() || family != family_of(u32::from(*vk)));
        if hotkey.vk != 0 {
            vks.push(hotkey.vk as u16);
        }
        if hold_ms == 0 {
            mouse_input::keys_tap(&vks);
            return Ok(());
        }
        mouse_input::keys_down(&vks);
        let result = self.wait_ms(hold_ms);
        mouse_input::keys_up(&vks);
        result
    }

    /// 今のマウスの位置でクリックする。`mods` の修飾キーを押しながら、`count` 回押して離す。
    /// 途中で止めるときも、ボタンと修飾キーは離してから戻る。
    unsafe fn click(&self, button: macros::MouseButton, count: u8, hold_ms: u32, mods: &Hotkey) -> Flow {
        mouse_input::modifiers_down(mods);
        let gap = macros::click_gap_ms(mouse_input::double_click_time());
        let mut result = Ok(());
        for i in 0..count.max(1) {
            if i > 0 {
                result = self.wait_ms(gap);
                if result.is_err() {
                    break;
                }
            }
            if hold_ms == 0 {
                mouse_input::button_tap(button);
            } else {
                mouse_input::button_down(button);
                result = self.wait_ms(hold_ms);
                mouse_input::button_up(button);
                if result.is_err() {
                    break;
                }
            }
        }
        if mods.alt || mods.win || (mods.ctrl && mods.shift) {
            // Alt・Win を離したときに、メニューやスタートが開かないように。Ctrl+Shift だけを押して
            // 離すと、入力方式の切り替えになることがあるので、そのときも同じようにする。
            sendinput::tap_mask();
        }
        mouse_input::modifiers_up(mods);
        result
    }
}

/// 修飾キーの種類（0 = Ctrl、1 = Shift、2 = Alt、3 = Win）。修飾キーでなければ `None`。
fn family_of(vk: u32) -> Option<u8> {
    if !remap_logic::is_modifier_vk(vk) {
        return None;
    }
    match vk {
        0x11 | 0xA2 | 0xA3 => Some(0),
        0x10 | 0xA0 | 0xA1 => Some(1),
        0x12 | 0xA4 | 0xA5 => Some(2),
        0x5B | 0x5C => Some(3),
        _ => None,
    }
}
