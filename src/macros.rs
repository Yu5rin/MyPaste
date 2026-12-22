//! マクロ（手順を順番に実行する動作）の判断ロジック。
//!
//! キー割り当ての動作「マクロ」は、キーを押す・文字を入れる・クリックする・待つ、といった
//! 手順（[`Step`]）の並びでできている。ここでは、`settings.json` の書き方
//! （[`MacroStepSetting`]）からの読み取りと検証、一覧に出す説明、くり返しの展開、
//! 記録したキー・マウスの操作をマクロの手順に整える処理（[`events_to_steps`]）を行う。
//! 実際に手順を実行するのは [`crate::actions`]、操作を記録するのはキーボードフック。
//!
//! Win32 API に触れないので、Linux 上でもテストを実行して確かめられる。

use serde::{Deserialize, Serialize};

use crate::remap_logic::{self, Hotkey};

/// 1 つのマクロに入れられる手順の数の上限。
pub const MAX_STEPS: usize = 200;
/// くり返しを展開したあとの手順の数の上限（誤って長大なくり返しを書いた場合に備える）。
pub const MAX_EXPANDED_STEPS: usize = 5000;
/// 待ち時間（「待つ」と、キーやボタンを押したままにする時間）の合計の上限（くり返しを含む）。
pub const MAX_TOTAL_MS: u64 = 60_000;
/// くり返しを入れ子にできる深さ。
pub const MAX_LOOP_DEPTH: usize = 3;
/// 1 つのくり返しの回数の上限。
pub const MAX_LOOP_COUNT: u32 = 1000;
/// 「待つ」1 つの長さの上限。
pub const MAX_WAIT_MS: u32 = 60_000;
/// キーやボタンを押したままにする時間の上限。
pub const MAX_HOLD_MS: u32 = 10_000;
/// ホイールを 1 回に回せる目盛りの数の上限（上へ・下へそれぞれ）。
pub const MAX_WHEEL: i32 = 120;
/// 「文字を入れる」1 つの文字数の上限。
pub const MAX_TEXT_CHARS: usize = 4000;
/// マウスを動かす先の座標の上限（絶対値）。
pub const MAX_COORD: i32 = 100_000;

/// マウスのボタン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    /// 横のボタン（ふつうは「戻る」）。
    X1,
    /// 横のボタン（ふつうは「進む」）。
    X2,
}

impl MouseButton {
    /// すべてのボタン（画面の一覧もこの順に並べる）。
    pub const ALL: [MouseButton; 5] = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::X1,
        MouseButton::X2,
    ];

    /// settings.json に書く名前。
    pub fn name(self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
            MouseButton::X1 => "x1",
            MouseButton::X2 => "x2",
        }
    }

    /// settings.json の名前から読む（大文字小文字は区別しない）。知らない名前は `None`。
    pub fn from_name(name: &str) -> Option<MouseButton> {
        let name = name.trim();
        MouseButton::ALL
            .into_iter()
            .find(|b| b.name().eq_ignore_ascii_case(name))
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            MouseButton::Left => "左",
            MouseButton::Right => "右",
            MouseButton::Middle => "中央",
            MouseButton::X1 => "戻る（X1）",
            MouseButton::X2 => "進む（X2）",
        }
    }
}

/// マウスを動かす先の決め方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveMode {
    /// 画面（すべてのモニターを合わせた仮想画面）の位置。物理ピクセル。
    Screen,
    /// 前面のウィンドウの左上からの位置。
    Window,
    /// 今のマウスの位置からどれだけ動かすか。
    Relative,
}

impl MoveMode {
    /// すべての決め方（画面の一覧もこの順に並べる）。
    pub const ALL: [MoveMode; 3] = [MoveMode::Screen, MoveMode::Window, MoveMode::Relative];

    /// settings.json に書く名前。
    pub fn name(self) -> &'static str {
        match self {
            MoveMode::Screen => "screen",
            MoveMode::Window => "window",
            MoveMode::Relative => "relative",
        }
    }

    /// settings.json の名前から読む（大文字小文字は区別しない）。知らない名前は `None`。
    pub fn from_name(name: &str) -> Option<MoveMode> {
        let name = name.trim();
        MoveMode::ALL.into_iter().find(|m| m.name().eq_ignore_ascii_case(name))
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            MoveMode::Screen => "画面",
            MoveMode::Window => "ウィンドウ内",
            MoveMode::Relative => "今の位置から",
        }
    }
}

/// マクロの手順 1 つ（内容を解析・検証済みのもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// キーを押して離す。`hold_ms` が 0 でなければ、その間押したままにする。
    /// キーは修飾キーそのもの（例 `"Ctrl"`）でもよい。
    Key { hotkey: Hotkey, hold_ms: u32 },
    /// 文字を入れる。`paste` が真ならクリップボードを使って一度に貼り付け、偽なら 1 文字ずつ
    /// キー入力として送る。`{date}`・`{time}`・`{datetime}` は実行するときに置き換える
    /// （[`crate::hotkey_rules::expand_placeholders`]）。
    Text { text: String, paste: bool },
    /// 今のマウスの位置でクリックする。`count` は 1〜3（ダブル・トリプルクリック）。
    /// `hold_ms` が 0 でなければ、その間ボタンを押したままにする（`count` は 1 のときだけ）。
    /// `mods` の修飾キー（`vk` は使わない）を押しながらクリックする（例 Ctrl+クリック）。
    Click {
        button: MouseButton,
        count: u8,
        hold_ms: u32,
        mods: Hotkey,
    },
    /// マウスを動かす。
    Move { mode: MoveMode, x: i32, y: i32 },
    /// ホイールを回す（目盛りの数。正は上・奥へ、負は下・手前へ）。
    Wheel { amount: i32 },
    /// 待つ。
    Wait { ms: u32 },
    /// プログラムやファイル・URL を開く。
    Run { target: String, args: String },
    /// 名前で選んだ定型文を貼り付ける。
    Snippet(String),
    /// クリップボードの文字を書式なしで貼り付ける。
    PastePlain,
    /// 今のマウスの位置を覚える。
    CursorSave,
    /// マウスを、覚えた位置へ戻す（覚えていなければ何もしない）。
    CursorRestore,
    /// ここから [`Step::LoopEnd`] までを `count` 回くり返す。
    LoopStart { count: u32 },
    /// くり返しの終わり。
    LoopEnd,
}

/// マクロの手順 1 つ分の設定（`settings.json` の書き方そのまま）。
///
/// 中身の解釈と検証は [`Step::from_setting`]・[`compile_steps`] で行う。手順の種類ごとに
/// 使う欄だけを書けばよく、書かない欄は既定値（空・0）になる。
///
/// | `type` | 使う欄 |
/// | --- | --- |
/// | `key` | `value`（例 `"Ctrl+A"`）、`hold_ms` |
/// | `text` | `value`（入れる文字）、`input`（`"paste"` か `"keys"`） |
/// | `click` | `button`（`left`/`right`/`middle`/`x1`/`x2`）、`count`、`hold_ms`、`mods`（例 `"Ctrl+Shift"`） |
/// | `move` | `mode`（`screen`/`window`/`relative`）、`x`、`y` |
/// | `wheel` | `amount` |
/// | `wait` | `ms` |
/// | `run` | `value`（開くもの）、`args` |
/// | `snippet` | `value`（定型文の名前） |
/// | `paste_plain`・`cursor_save`・`cursor_restore`・`loop_end` | なし |
/// | `loop_start` | `count`（くり返す回数） |
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MacroStepSetting {
    /// 手順の種類。
    #[serde(rename = "type")]
    pub r#type: String,
    /// 送るキー・入れる文字・開くもの・定型文の名前。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// プログラムを開くときの引数。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub args: String,
    /// 文字の入れ方（`"paste"` か `"keys"`）。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub input: String,
    /// クリックするボタン。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub button: String,
    /// クリックの回数・くり返しの回数。
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub count: u32,
    /// キーやボタンを押したままにする時間（ミリ秒）。
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub hold_ms: u32,
    /// クリックするときに押しておく修飾キー（例 `"Ctrl+Shift"`）。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mods: String,
    /// マウスを動かす先の決め方。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub x: i32,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub y: i32,
    /// ホイールを回す目盛りの数。
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub amount: i32,
    /// 待つ時間（ミリ秒）。
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub ms: u32,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

/// 修飾キーだけの書き方（`"Ctrl+Shift"`）を読む。空なら修飾キーなし。
/// 左右を分けた名前（`LCtrl` など）も受け付けるが、左右は区別しない。
pub fn parse_mods(text: &str) -> Result<Hotkey, String> {
    let mut mods = Hotkey::NONE;
    let text = text.trim();
    if text.is_empty() {
        return Ok(mods);
    }
    for part in text.split('+').map(str::trim) {
        match remap_logic::find_modifier(part) {
            Some(0x11 | 0xA2 | 0xA3) => mods.ctrl = true,
            Some(0x10 | 0xA0 | 0xA1) => mods.shift = true,
            Some(0x12 | 0xA4 | 0xA5) => mods.alt = true,
            Some(0x5B | 0x5C) => mods.win = true,
            _ if part.is_empty() => return Err(format!("「{text}」の書き方が正しくありません")),
            _ => return Err(format!("修飾キー「{part}」には対応していません（Ctrl・Shift・Alt・Win）")),
        }
    }
    Ok(mods)
}

/// 修飾キーだけを `"Ctrl+Shift"` の形にする（[`parse_mods`] で読み戻せる）。無ければ空。
pub fn format_mods(mods: &Hotkey) -> String {
    let mut parts = Vec::new();
    if mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.win {
        parts.push("Win");
    }
    parts.join("+")
}

fn check_hold(hold_ms: u32) -> Result<(), String> {
    if hold_ms > MAX_HOLD_MS {
        return Err(format!(
            "押したままにする時間は {} 秒までにしてください",
            format_seconds(u64::from(MAX_HOLD_MS))
        ));
    }
    Ok(())
}

impl Step {
    /// settings.json の書き方から読み、手順 1 つとして検証する（くり返しの対応は
    /// [`compile_steps`] で確かめる）。
    pub fn from_setting(setting: &MacroStepSetting) -> Result<Step, String> {
        let kind = setting.r#type.trim().to_ascii_lowercase();
        let value = setting.value.trim();
        let step = match kind.as_str() {
            "key" => {
                if value.is_empty() {
                    return Err("押すキーを書いてください（例: Ctrl+A）".into());
                }
                check_hold(setting.hold_ms)?;
                Step::Key {
                    hotkey: Hotkey::parse(value)?,
                    hold_ms: setting.hold_ms,
                }
            }
            "text" => {
                // 入れる文字は前後の空白や改行も意味があるので、そのまま使う。
                if setting.value.is_empty() {
                    return Err("入れる文字を書いてください".into());
                }
                if setting.value.chars().count() > MAX_TEXT_CHARS {
                    return Err(format!("入れる文字は {MAX_TEXT_CHARS} 文字までにしてください"));
                }
                Step::Text {
                    text: setting.value.clone(),
                    paste: !setting.input.trim().eq_ignore_ascii_case("keys"),
                }
            }
            "click" => {
                let button = if setting.button.trim().is_empty() {
                    MouseButton::Left
                } else {
                    MouseButton::from_name(&setting.button).ok_or_else(|| {
                        format!(
                            "ボタン「{}」には対応していません（left・right・middle・x1・x2）",
                            setting.button.trim()
                        )
                    })?
                };
                let count = match setting.count {
                    0 | 1 => 1,
                    n @ 2..=3 => n as u8,
                    _ => return Err("クリックの回数は 1〜3 回にしてください".into()),
                };
                check_hold(setting.hold_ms)?;
                if count > 1 && setting.hold_ms > 0 {
                    return Err("ボタンを押したままにするときは、クリックの回数を 1 回にしてください".into());
                }
                Step::Click {
                    button,
                    count,
                    hold_ms: setting.hold_ms,
                    mods: parse_mods(&setting.mods)?,
                }
            }
            "move" => {
                let mode = if setting.mode.trim().is_empty() {
                    MoveMode::Screen
                } else {
                    MoveMode::from_name(&setting.mode).ok_or_else(|| {
                        format!(
                            "動かし方「{}」には対応していません（screen・window・relative）",
                            setting.mode.trim()
                        )
                    })?
                };
                // abs() は i32::MIN で溢れるので、符号なしで比べる。
                let limit = MAX_COORD.unsigned_abs();
                if setting.x.unsigned_abs() > limit || setting.y.unsigned_abs() > limit {
                    return Err(format!("位置は -{MAX_COORD}〜{MAX_COORD} の範囲で書いてください"));
                }
                if mode == MoveMode::Relative && setting.x == 0 && setting.y == 0 {
                    return Err("動かす量が 0 です（x か y を書いてください）".into());
                }
                Step::Move {
                    mode,
                    x: setting.x,
                    y: setting.y,
                }
            }
            "wheel" => {
                if setting.amount == 0 {
                    return Err("ホイールを回す量を書いてください（上へは正の数、下へは負の数）".into());
                }
                if setting.amount.unsigned_abs() > MAX_WHEEL.unsigned_abs() {
                    return Err(format!("ホイールを回す量は {MAX_WHEEL} 目盛りまでにしてください"));
                }
                Step::Wheel {
                    amount: setting.amount,
                }
            }
            "wait" => {
                if setting.ms == 0 || setting.ms > MAX_WAIT_MS {
                    return Err(format!(
                        "待つ時間は 1 ミリ秒〜{} 秒にしてください",
                        format_seconds(u64::from(MAX_WAIT_MS))
                    ));
                }
                Step::Wait { ms: setting.ms }
            }
            "run" => {
                let target = value.trim_matches('"').trim();
                if target.is_empty() {
                    return Err("開くもの（プログラム・ファイル・URL）を書いてください".into());
                }
                Step::Run {
                    target: target.to_string(),
                    args: setting.args.trim().to_string(),
                }
            }
            "snippet" => {
                if value.is_empty() {
                    return Err("貼り付ける定型文の名前を書いてください".into());
                }
                Step::Snippet(value.to_string())
            }
            "paste_plain" => Step::PastePlain,
            "cursor_save" => Step::CursorSave,
            "cursor_restore" => Step::CursorRestore,
            "loop_start" => {
                if setting.count == 0 || setting.count > MAX_LOOP_COUNT {
                    return Err(format!("くり返す回数は 1〜{MAX_LOOP_COUNT} 回にしてください"));
                }
                Step::LoopStart {
                    count: setting.count,
                }
            }
            "loop_end" => Step::LoopEnd,
            "" => return Err("手順の種類が書かれていません".into()),
            _ => {
                return Err(format!(
                    "「{}」という手順には対応していません",
                    setting.r#type.trim()
                ))
            }
        };
        Ok(step)
    }

    /// settings.json の書き方にする（[`Step::from_setting`] で同じ手順に読み戻せる）。
    // 手順の編集画面と記録（画面の担当）で使う。
    #[allow(dead_code)]
    pub fn to_setting(&self) -> MacroStepSetting {
        let base = |kind: &str| MacroStepSetting {
            r#type: kind.to_string(),
            ..Default::default()
        };
        match self {
            Step::Key { hotkey, hold_ms } => MacroStepSetting {
                value: hotkey.format(),
                hold_ms: *hold_ms,
                ..base("key")
            },
            Step::Text { text, paste } => MacroStepSetting {
                value: text.clone(),
                input: if *paste { "paste" } else { "keys" }.to_string(),
                ..base("text")
            },
            Step::Click {
                button,
                count,
                hold_ms,
                mods,
            } => MacroStepSetting {
                button: button.name().to_string(),
                count: u32::from(*count),
                hold_ms: *hold_ms,
                mods: format_mods(mods),
                ..base("click")
            },
            Step::Move { mode, x, y } => MacroStepSetting {
                mode: mode.name().to_string(),
                x: *x,
                y: *y,
                ..base("move")
            },
            Step::Wheel { amount } => MacroStepSetting {
                amount: *amount,
                ..base("wheel")
            },
            Step::Wait { ms } => MacroStepSetting {
                ms: *ms,
                ..base("wait")
            },
            Step::Run { target, args } => MacroStepSetting {
                value: target.clone(),
                args: args.clone(),
                ..base("run")
            },
            Step::Snippet(name) => MacroStepSetting {
                value: name.clone(),
                ..base("snippet")
            },
            Step::PastePlain => base("paste_plain"),
            Step::CursorSave => base("cursor_save"),
            Step::CursorRestore => base("cursor_restore"),
            Step::LoopStart { count } => MacroStepSetting {
                count: *count,
                ..base("loop_start")
            },
            Step::LoopEnd => base("loop_end"),
        }
    }

    /// この手順 1 回で待つ時間（「待つ」と、キーやボタンを押したままにする時間）。
    fn wait_ms(&self) -> u64 {
        match self {
            Step::Wait { ms } => u64::from(*ms),
            Step::Key { hold_ms, .. } => u64::from(*hold_ms),
            Step::Click { hold_ms, count, .. } => u64::from(*hold_ms) * u64::from(*count),
            _ => 0,
        }
    }
}

/// 手順の並びを読み、検証する。誤りは「手順 3: ...」のように何番目かを付けて返す。
///
/// 確かめること: 1 つ以上・[`MAX_STEPS`] 個まで、くり返しの始まりと終わりが対応している、
/// くり返しは [`MAX_LOOP_DEPTH`] 重まで、中身の無いくり返しが無い、くり返しを展開した手順の数が
/// [`MAX_EXPANDED_STEPS`] まで、待ち時間の合計が [`MAX_TOTAL_MS`] まで。
pub fn compile_steps(settings: &[MacroStepSetting]) -> Result<Vec<Step>, String> {
    if settings.is_empty() {
        return Err("手順を 1 つ以上入れてください".into());
    }
    if settings.len() > MAX_STEPS {
        return Err(format!("手順は {MAX_STEPS} 個までにしてください"));
    }
    let steps = settings
        .iter()
        .enumerate()
        .map(|(i, s)| Step::from_setting(s).map_err(|e| format!("手順 {}: {e}", i + 1)))
        .collect::<Result<Vec<_>, _>>()?;
    validate_steps(&steps)?;
    Ok(steps)
}

/// 読み取り済みの手順の並びを検証する（[`compile_steps`] の後半。画面で組み立てた手順にも使える）。
pub fn validate_steps(steps: &[Step]) -> Result<(), String> {
    if steps.is_empty() {
        return Err("手順を 1 つ以上入れてください".into());
    }
    if steps.len() > MAX_STEPS {
        return Err(format!("手順は {MAX_STEPS} 個までにしてください"));
    }
    // くり返しの始まりの位置を積む。
    let mut open: Vec<usize> = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        match step {
            Step::LoopStart { .. } => {
                if open.len() >= MAX_LOOP_DEPTH {
                    return Err(format!(
                        "手順 {}: くり返しの中のくり返しは {MAX_LOOP_DEPTH} 重までにしてください",
                        i + 1
                    ));
                }
                open.push(i);
            }
            Step::LoopEnd => match open.pop() {
                None => {
                    return Err(format!(
                        "手順 {}: 「くり返しここまで」に対応する「ここから くり返す」がありません",
                        i + 1
                    ))
                }
                Some(start) if start + 1 == i => {
                    return Err(format!("手順 {}: くり返しの中に手順がありません", start + 1))
                }
                Some(_) => {}
            },
            _ => {}
        }
    }
    if let Some(&start) = open.last() {
        return Err(format!(
            "手順 {}: 「ここから くり返す」に対応する「くり返しここまで」がありません",
            start + 1
        ));
    }
    let expanded = expanded_len(steps);
    if expanded > MAX_EXPANDED_STEPS as u64 {
        return Err(format!(
            "くり返しを数えると手順が {expanded} 個になります。{MAX_EXPANDED_STEPS} 個までにしてください"
        ));
    }
    let total = total_wait_ms(steps);
    if total > MAX_TOTAL_MS {
        return Err(format!(
            "待ち時間の合計（くり返しを含む）が {} 秒になります。{} 秒までにしてください",
            format_seconds(total),
            format_seconds(MAX_TOTAL_MS)
        ));
    }
    Ok(())
}

/// 手順を、くり返しの回数を掛けながら 1 つずつ見る（くり返しの印そのものは渡さない）。
/// 2 つ目の引数は、その手順が実行される回数。
fn walk(steps: &[Step], mut visit: impl FnMut(&Step, u64)) {
    let mut times: Vec<u64> = Vec::new();
    let mut current: u64 = 1;
    for step in steps {
        match step {
            Step::LoopStart { count } => {
                times.push(current);
                current = current.saturating_mul(u64::from(*count));
            }
            Step::LoopEnd => current = times.pop().unwrap_or(1),
            step => visit(step, current),
        }
    }
}

/// くり返しを展開したあとの手順の数。
fn expanded_len(steps: &[Step]) -> u64 {
    let mut total: u64 = 0;
    walk(steps, |_, times| total = total.saturating_add(times));
    total
}

/// 待ち時間（「待つ」と、キーやボタンを押したままにする時間）の合計。くり返しの回数も掛ける。
pub fn total_wait_ms(steps: &[Step]) -> u64 {
    let mut total: u64 = 0;
    walk(steps, |step, times| {
        total = total.saturating_add(step.wait_ms().saturating_mul(times));
    });
    total
}

/// `start` にある「ここから くり返す」に対応する「くり返しここまで」の位置。
/// `start` がくり返しの始まりでないときや、対応する終わりが無いときは `None`。
///
/// 実行するときに、展開せずに入れ子のまま進める場合に使う。
// マクロの実行（実行の担当）で使う。
#[allow(dead_code)]
pub fn loop_end_index(steps: &[Step], start: usize) -> Option<usize> {
    if !matches!(steps.get(start), Some(Step::LoopStart { .. })) {
        return None;
    }
    let mut depth = 0usize;
    for (i, step) in steps.iter().enumerate().skip(start) {
        match step {
            Step::LoopStart { .. } => depth += 1,
            Step::LoopEnd => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// くり返しを展開して、実行する順に並べた手順にする（くり返しの印は含まない）。
///
/// [`compile_steps`] で検証した手順に使う。念のため、[`MAX_EXPANDED_STEPS`] 個で打ち切る。
/// 対応しない「くり返しここまで」は無視し、終わりの無いくり返しは最後までをくり返す。
// マクロの実行（実行の担当）で使う。
#[allow(dead_code)]
pub fn expand(steps: &[Step]) -> Vec<Step> {
    fn expand_into(steps: &[Step], out: &mut Vec<Step>) {
        let mut i = 0;
        while i < steps.len() && out.len() < MAX_EXPANDED_STEPS {
            match &steps[i] {
                Step::LoopStart { count } => {
                    let end = loop_end_index(steps, i).unwrap_or(steps.len());
                    let body = &steps[i + 1..end];
                    for _ in 0..*count {
                        if out.len() >= MAX_EXPANDED_STEPS {
                            break;
                        }
                        expand_into(body, out);
                    }
                    i = end + 1;
                }
                Step::LoopEnd => i += 1,
                step => {
                    out.push(step.clone());
                    i += 1;
                }
            }
        }
    }
    let mut out = Vec::new();
    expand_into(steps, &mut out);
    out
}

/// ミリ秒を「1.25」のような秒の書き方にする（余分な 0 は付けない）。
pub fn format_seconds(ms: u64) -> String {
    let (secs, frac) = (ms / 1000, ms % 1000);
    if frac == 0 {
        return secs.to_string();
    }
    let frac = format!("{frac:03}");
    format!("{secs}.{}", frac.trim_end_matches('0'))
}

/// 一覧に出すために、文字を 1 行・決まった長さまでに縮める。
fn short(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or("");
    let cut: String = first.chars().take(max_chars).collect();
    if cut.chars().count() < text.chars().count() {
        format!("{cut}…")
    } else {
        cut
    }
}

/// 手順の編集画面の一覧に出す 1 行の説明。
pub fn describe_step(step: &Step) -> String {
    match step {
        Step::Key { hotkey, hold_ms } => {
            if *hold_ms > 0 {
                format!(
                    "キー {}（{} 秒押したまま）",
                    hotkey.format(),
                    format_seconds(u64::from(*hold_ms))
                )
            } else {
                format!("キー {}", hotkey.format())
            }
        }
        Step::Text { text, paste } => format!(
            "文字「{}」を{}",
            short(text, 20),
            if *paste { "貼り付け" } else { "入力" }
        ),
        Step::Click {
            button,
            count,
            hold_ms,
            mods,
        } => {
            let mut parts = vec![button.label().to_string()];
            match count {
                2 => parts.push("ダブル".into()),
                3 => parts.push("トリプル".into()),
                _ => {}
            }
            if mods.has_modifiers() {
                parts.push(format!("{} を押しながら", format_mods(mods)));
            }
            if *hold_ms > 0 {
                parts.push(format!("{} 秒押したまま", format_seconds(u64::from(*hold_ms))));
            }
            format!("クリック（{}）", parts.join("・"))
        }
        Step::Move { mode, x, y } => match mode {
            MoveMode::Relative => format!("マウスを ({x:+}, {y:+}) だけ動かす"),
            _ => format!("マウスを ({x}, {y}) へ動かす（{}）", mode.label()),
        },
        Step::Wheel { amount } => format!(
            "ホイールを{} {} 目盛り回す",
            if *amount > 0 { "上へ" } else { "下へ" },
            amount.unsigned_abs()
        ),
        Step::Wait { ms } => format!("{} 秒待つ", format_seconds(u64::from(*ms))),
        Step::Run { target, args } => {
            if args.is_empty() {
                format!("「{}」を開く", short(target, 30))
            } else {
                format!("「{}」を開く（引数 {}）", short(target, 30), short(args, 20))
            }
        }
        Step::Snippet(name) => format!("定型文「{}」を貼り付け", short(name, 20)),
        Step::PastePlain => "書式なしで貼り付け".into(),
        Step::CursorSave => "マウスの位置を覚える".into(),
        Step::CursorRestore => "マウスを覚えた位置へ戻す".into(),
        Step::LoopStart { count } => format!("ここから {count} 回くり返す"),
        Step::LoopEnd => "くり返しここまで".into(),
    }
}

// --- 記録 ---
//
// ここから下は、操作の記録（キーボード・マウスのフックと画面の担当）で使う。それまでは
// 本体から呼ばれないので、入口の [`events_to_steps`] だけ dead_code の警告を止めている。

/// 記録したキーやマウスの操作 1 つ。`time_ms` は記録を始めてからの時間（またはフックの時刻）で、
/// 前後の差だけを使う。マウスを動かしただけの操作は記録しない。
// フック（記録の担当）が作る。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedEvent {
    KeyDown { vk: u32, time_ms: u32 },
    KeyUp { vk: u32, time_ms: u32 },
    MouseDown { button: MouseButton, x: i32, y: i32, time_ms: u32 },
    MouseUp { button: MouseButton, x: i32, y: i32, time_ms: u32 },
}

/// 記録した操作を手順に整えるときの決まり。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordOptions {
    /// 操作の間がこれより長ければ「待つ」を入れる（ミリ秒）。ボタンをこれ以上押していれば
    /// 「押したまま」にする。
    pub min_wait_ms: u32,
    /// 「待つ」1 つの長さの上限（これより長い間は、この長さにする）。
    pub max_wait_ms: u32,
    /// クリックの前に、クリックした位置（画面の位置）へマウスを動かす手順を入れるか。
    /// 入れなければ、実行するときの今のマウスの位置でクリックする。
    pub include_positions: bool,
    /// 修飾キーなし（Shift は可）で続けて打った文字を、1 つの「文字を入れる」にまとめるか。
    pub merge_text: bool,
}

impl Default for RecordOptions {
    fn default() -> Self {
        RecordOptions {
            min_wait_ms: 300,
            max_wait_ms: 10_000,
            include_positions: false,
            merge_text: true,
        }
    }
}

/// 続けて押したクリックを、ダブル・トリプルクリックにまとめる間隔と、位置のずれの上限。
const CLICK_MERGE_MS: u32 = 400;
const CLICK_MERGE_PX: i32 = 4;

/// 記録した操作を整理した中間の形。
#[derive(Debug, Clone)]
enum Act {
    Key {
        hotkey: Hotkey,
        start: u32,
        end: u32,
    },
    Click {
        button: MouseButton,
        x: i32,
        y: i32,
        mods: Hotkey,
        start: u32,
        end: u32,
        count: u8,
    },
}

impl Act {
    fn start(&self) -> u32 {
        match self {
            Act::Key { start, .. } | Act::Click { start, .. } => *start,
        }
    }

    fn end(&self) -> u32 {
        match self {
            Act::Key { end, .. } | Act::Click { end, .. } => *end,
        }
    }
}

/// 押している修飾キー（仮想キーコード）から、組み合わせの印を作る。
fn held_flags(held: &[u32]) -> Hotkey {
    let mut flags = Hotkey::NONE;
    for vk in held {
        match vk {
            0x11 | 0xA2 | 0xA3 => flags.ctrl = true,
            0x10 | 0xA0 | 0xA1 => flags.shift = true,
            0x12 | 0xA4 | 0xA5 => flags.alt = true,
            0x5B | 0x5C => flags.win = true,
            _ => {}
        }
    }
    flags
}

/// 修飾キーなし（Shift は可）で押したキーが、どの配列（英語・日本語）でも同じ文字になるなら、
/// その文字。CapsLock は切れているものとみなす。記号は配列によって違うものが多いので、
/// 同じになる `, . / -` だけを扱う。
fn typed_char(hotkey: &Hotkey) -> Option<char> {
    if hotkey.ctrl || hotkey.alt || hotkey.win {
        return None;
    }
    let shift = hotkey.shift;
    let vk = hotkey.vk;
    match vk {
        0x41..=0x5A => {
            let c = char::from_u32(vk)?;
            Some(if shift { c } else { c.to_ascii_lowercase() })
        }
        0x30..=0x39 if !shift => char::from_u32(vk),
        0x60..=0x69 if !shift => char::from_u32(vk - 0x60 + 0x30),
        0x20 if !shift => Some(' '),
        0xBC => Some(if shift { '<' } else { ',' }),
        0xBE => Some(if shift { '>' } else { '.' }),
        0xBF => Some(if shift { '?' } else { '/' }),
        0xBD if !shift => Some('-'),
        _ => None,
    }
}

/// 50 ミリ秒単位に丸める。
fn round_50(ms: u32) -> u32 {
    ms.saturating_add(25) / 50 * 50
}

/// 記録したキーやマウスの操作を、マクロの手順に整える。
///
/// - 修飾キーとキーの組み合わせは 1 つの「キー」にする（例 Ctrl を押しながら A → `Ctrl+A`）。
///   修飾キーだけを押して離したときは、その修飾キー（例 `LCtrl`）を押す手順にする。
/// - 修飾キーなし（Shift は可）で続けて打った文字・数字・空白と一部の記号は、2 文字以上なら
///   1 つの「文字を入れる」（1 文字ずつ入力）にまとめる（`options.merge_text`）。
/// - ボタンを押して離したら「クリック」にする（今のマウスの位置でクリックする）。
///   [`CLICK_MERGE_MS`] 以内に同じボタンをほぼ同じ位置で続けて押したら、ダブル・トリプル
///   クリックにまとめる。`options.include_positions` なら、クリックの前に画面の位置へ
///   マウスを動かす手順を入れる。ドラッグ（押したまま動かす）は、押した位置のクリックになる。
/// - 操作の間が `options.min_wait_ms` より長ければ「待つ」を入れる（50 ミリ秒単位、
///   `options.max_wait_ms` まで）。
/// - 対応していないキーの操作は飛ばす。記録を止めるキーは、呼ぶ側で除いておく。
// 操作の記録（フックと画面の担当）で使う。
#[allow(dead_code)]
pub fn events_to_steps(events: &[RecordedEvent], options: RecordOptions) -> Vec<Step> {
    // 1. 操作を「キー」と「クリック」に整理する。
    let mut acts: Vec<Act> = Vec::new();
    let mut held: Vec<u32> = Vec::new();
    // 修飾キーだけを押しているとき、その修飾キーと押した時刻・そのときの組み合わせ。
    let mut pending_mod: Option<(u32, u32, Hotkey)> = None;
    // 押したままのキーとボタン（acts の位置）。
    let mut open_keys: Vec<(u32, usize)> = Vec::new();
    let mut open_buttons: Vec<(MouseButton, usize)> = Vec::new();
    for event in events {
        match *event {
            RecordedEvent::KeyDown { vk, time_ms } => {
                let vk = remap_logic::canonical_vk(vk);
                if remap_logic::is_modifier_vk(vk) {
                    // 押し続けて繰り返し届いた分は数えない。
                    if !held.contains(&vk) {
                        pending_mod = Some((vk, time_ms, held_flags(&held)));
                        held.push(vk);
                    }
                    continue;
                }
                pending_mod = None;
                if remap_logic::key_name(vk).is_none() {
                    continue;
                }
                let hotkey = Hotkey {
                    vk,
                    ..held_flags(&held)
                };
                acts.push(Act::Key {
                    hotkey,
                    start: time_ms,
                    end: time_ms,
                });
                open_keys.retain(|(v, _)| *v != vk);
                open_keys.push((vk, acts.len() - 1));
            }
            RecordedEvent::KeyUp { vk, time_ms } => {
                let vk = remap_logic::canonical_vk(vk);
                if remap_logic::is_modifier_vk(vk) {
                    held.retain(|v| *v != vk);
                    if let Some((pending, start, flags)) = pending_mod {
                        if pending == vk {
                            acts.push(Act::Key {
                                hotkey: Hotkey { vk, ..flags },
                                start,
                                end: time_ms,
                            });
                            pending_mod = None;
                        }
                    }
                    continue;
                }
                if let Some(pos) = open_keys.iter().position(|(v, _)| *v == vk) {
                    let (_, index) = open_keys.remove(pos);
                    if let Act::Key { end, .. } = &mut acts[index] {
                        *end = time_ms;
                    }
                }
            }
            RecordedEvent::MouseDown {
                button,
                x,
                y,
                time_ms,
            } => {
                pending_mod = None;
                acts.push(Act::Click {
                    button,
                    x,
                    y,
                    mods: held_flags(&held),
                    start: time_ms,
                    end: time_ms,
                    count: 1,
                });
                open_buttons.retain(|(b, _)| *b != button);
                open_buttons.push((button, acts.len() - 1));
            }
            RecordedEvent::MouseUp { button, time_ms, .. } => {
                if let Some(pos) = open_buttons.iter().position(|(b, _)| *b == button) {
                    let (_, index) = open_buttons.remove(pos);
                    if let Act::Click { end, .. } = &mut acts[index] {
                        *end = time_ms;
                    }
                }
            }
        }
    }

    // 2. 続けて押したクリックをまとめる（押したままにしたクリックはまとめない）。
    let is_hold = |start: u32, end: u32| end.saturating_sub(start) >= options.min_wait_ms;
    let mut merged: Vec<Act> = Vec::new();
    for act in acts {
        if let (
            Some(Act::Click {
                button: pb,
                x: px,
                y: py,
                mods: pm,
                start: ps,
                end: pe,
                count: pc,
            }),
            Act::Click {
                button,
                x,
                y,
                mods,
                start,
                end,
                ..
            },
        ) = (merged.last_mut(), &act)
        {
            if *pb == *button
                && *pm == *mods
                && *pc < 3
                && !is_hold(*ps, *pe)
                && !is_hold(*start, *end)
                && start.saturating_sub(*pe) <= CLICK_MERGE_MS
                && (x - *px).abs() <= CLICK_MERGE_PX
                && (y - *py).abs() <= CLICK_MERGE_PX
            {
                *pc += 1;
                *pe = *end;
                continue;
            }
        }
        merged.push(act);
    }

    // 3. 手順にする。間が空いたところに「待つ」を入れ、続けて打った文字をまとめる。
    let mut steps: Vec<Step> = Vec::new();
    let mut run: Vec<(char, Hotkey)> = Vec::new();
    let flush = |run: &mut Vec<(char, Hotkey)>, steps: &mut Vec<Step>| {
        match run.len() {
            0 => {}
            1 => steps.push(Step::Key {
                hotkey: run[0].1,
                hold_ms: 0,
            }),
            _ => steps.push(Step::Text {
                text: run.iter().map(|(c, _)| *c).collect(),
                paste: false,
            }),
        }
        run.clear();
    };
    let mut prev_end: Option<u32> = None;
    for act in &merged {
        let gap = prev_end.map_or(0, |end| act.start().saturating_sub(end));
        let wait = (gap > options.min_wait_ms)
            .then(|| round_50(gap).min(options.max_wait_ms))
            .filter(|ms| *ms > 0);
        prev_end = Some(prev_end.map_or(act.end(), |p| p.max(act.end())));
        if let Act::Key { hotkey, .. } = act {
            if let Some(c) = typed_char(hotkey).filter(|_| options.merge_text) {
                if wait.is_some() || run.is_empty() {
                    flush(&mut run, &mut steps);
                    if let Some(ms) = wait {
                        steps.push(Step::Wait { ms });
                    }
                }
                run.push((c, *hotkey));
                continue;
            }
        }
        flush(&mut run, &mut steps);
        if let Some(ms) = wait {
            steps.push(Step::Wait { ms });
        }
        match act {
            Act::Key { hotkey, .. } => steps.push(Step::Key {
                hotkey: *hotkey,
                hold_ms: 0,
            }),
            Act::Click {
                button,
                x,
                y,
                mods,
                start,
                end,
                count,
            } => {
                if options.include_positions {
                    steps.push(Step::Move {
                        mode: MoveMode::Screen,
                        x: *x,
                        y: *y,
                    });
                }
                let hold_ms = if *count == 1 && is_hold(*start, *end) {
                    round_50(end - start).min(MAX_HOLD_MS)
                } else {
                    0
                };
                steps.push(Step::Click {
                    button: *button,
                    count: *count,
                    hold_ms,
                    mods: Hotkey { vk: 0, ..*mods },
                });
            }
        }
    }
    flush(&mut run, &mut steps);
    steps
}

/// 記録した手順の待ち時間（「待つ」と押したままの時間）の合計が `budget` ミリ秒に収まるよう、
/// 同じ割合で縮める（記録は最長 120 秒なので、そのままでは [`MAX_TOTAL_MS`] を超えることがある）。
/// 「待つ」から縮め、それでも足りなければ「待つ」を除いて押したままの時間を縮める。
/// 0 になった「待つ」は除く。くり返しの無い並び（記録したもの）に使う。縮めたら真。
// 操作の記録（画面の担当）で使う。
#[allow(dead_code)]
pub fn fit_waits(steps: &mut Vec<Step>, budget: u64) -> bool {
    let holds: u64 = steps
        .iter()
        .filter(|s| !matches!(s, Step::Wait { .. }))
        .map(Step::wait_ms)
        .sum();
    let waits: u64 = steps
        .iter()
        .filter_map(|s| match s {
            Step::Wait { ms } => Some(u64::from(*ms)),
            _ => None,
        })
        .sum();
    if holds.saturating_add(waits) <= budget {
        return false;
    }
    // 切り捨てで縮めるので、合計は必ず上限以下になる。
    let scale = |value: u32, part: u64, total: u64| -> u32 {
        (u128::from(value) * u128::from(part) / u128::from(total.max(1))) as u32
    };
    if holds > budget {
        steps.retain(|s| !matches!(s, Step::Wait { .. }));
        for step in steps.iter_mut() {
            match step {
                Step::Key { hold_ms, .. } | Step::Click { hold_ms, .. } => {
                    *hold_ms = scale(*hold_ms, budget, holds);
                }
                _ => {}
            }
        }
    } else {
        let room = budget - holds;
        for step in steps.iter_mut() {
            if let Step::Wait { ms } = step {
                *ms = scale(*ms, room, waits);
            }
        }
        steps.retain(|s| !matches!(s, Step::Wait { ms: 0 }));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(kind: &str) -> MacroStepSetting {
        MacroStepSetting {
            r#type: kind.into(),
            ..Default::default()
        }
    }

    fn key(text: &str) -> Step {
        Step::Key {
            hotkey: Hotkey::parse(text).unwrap(),
            hold_ms: 0,
        }
    }

    fn wait(ms: u32) -> Step {
        Step::Wait { ms }
    }

    fn click(button: MouseButton, count: u8) -> Step {
        Step::Click {
            button,
            count,
            hold_ms: 0,
            mods: Hotkey::NONE,
        }
    }

    fn all_kinds() -> Vec<Step> {
        vec![
            key("Ctrl+A"),
            Step::Key {
                hotkey: Hotkey::parse("RCtrl").unwrap(),
                hold_ms: 500,
            },
            Step::Text {
                text: " こんにちは\n{date} ".into(),
                paste: true,
            },
            Step::Text {
                text: "abc".into(),
                paste: false,
            },
            Step::Click {
                button: MouseButton::Right,
                count: 1,
                hold_ms: 800,
                mods: parse_mods("Ctrl+Shift").unwrap(),
            },
            click(MouseButton::X2, 3),
            Step::Move {
                mode: MoveMode::Window,
                x: 120,
                y: 40,
            },
            Step::Move {
                mode: MoveMode::Relative,
                x: -5,
                y: 0,
            },
            Step::Move {
                mode: MoveMode::Screen,
                x: 0,
                y: 0,
            },
            Step::Wheel { amount: -3 },
            wait(250),
            Step::Run {
                target: "C:\\Tools\\My App.exe".into(),
                args: "--new".into(),
            },
            Step::Snippet("住所".into()),
            Step::PastePlain,
            Step::CursorSave,
            Step::CursorRestore,
            Step::LoopStart { count: 3 },
            key("Down"),
            Step::LoopEnd,
        ]
    }

    #[test]
    fn round_trips_every_kind() {
        let steps = all_kinds();
        let settings: Vec<MacroStepSetting> = steps.iter().map(Step::to_setting).collect();
        assert_eq!(compile_steps(&settings).unwrap(), steps);
        // JSON を通しても同じ
        let json = serde_json::to_string(&settings).unwrap();
        let back: Vec<MacroStepSetting> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, settings);
        // 使わない欄は書き出さない
        assert_eq!(
            serde_json::to_string(&wait(500).to_setting()).unwrap(),
            r#"{"type":"wait","ms":500}"#
        );
        assert_eq!(
            serde_json::to_string(&Step::PastePlain.to_setting()).unwrap(),
            r#"{"type":"paste_plain"}"#
        );
    }

    #[test]
    fn reads_leniently() {
        let steps: Vec<MacroStepSetting> = serde_json::from_str(
            r#"[
                {"type":"KEY","value":" ctrl+a "},
                {"type":"click"},
                {"type":"click","button":"Right","count":2,"mods":"ctrl"},
                {"type":"move","x":10,"y":20},
                {"type":"text","value":"あ"},
                {"type":"text","value":"い","input":"keys"},
                {"type":"run","value":" \"notepad.exe\" "}
            ]"#,
        )
        .unwrap();
        let steps = compile_steps(&steps).unwrap();
        assert_eq!(steps[0], key("Ctrl+A"));
        assert_eq!(steps[1], click(MouseButton::Left, 1));
        assert_eq!(
            steps[2],
            Step::Click {
                button: MouseButton::Right,
                count: 2,
                hold_ms: 0,
                mods: parse_mods("Ctrl").unwrap()
            }
        );
        assert_eq!(
            steps[3],
            Step::Move {
                mode: MoveMode::Screen,
                x: 10,
                y: 20
            }
        );
        assert_eq!(
            steps[4],
            Step::Text {
                text: "あ".into(),
                paste: true
            }
        );
        assert_eq!(
            steps[5],
            Step::Text {
                text: "い".into(),
                paste: false
            }
        );
        assert_eq!(
            steps[6],
            Step::Run {
                target: "notepad.exe".into(),
                args: String::new()
            }
        );
    }

    #[test]
    fn rejects_bad_steps_with_number() {
        let bad = |s: MacroStepSetting| {
            let e = compile_steps(&[st("paste_plain"), s]).unwrap_err();
            assert!(e.starts_with("手順 2: "), "{e}");
            e
        };
        assert!(bad(st("fly")).contains("「fly」という手順には対応していません"));
        bad(st(""));
        bad(st("key"));
        bad(MacroStepSetting {
            value: "Ctrl+Nope".into(),
            ..st("key")
        });
        bad(MacroStepSetting {
            value: "A".into(),
            hold_ms: MAX_HOLD_MS + 1,
            ..st("key")
        });
        bad(st("text"));
        bad(MacroStepSetting {
            value: "あ".repeat(MAX_TEXT_CHARS + 1),
            ..st("text")
        });
        bad(MacroStepSetting {
            button: "thumb".into(),
            ..st("click")
        });
        bad(MacroStepSetting {
            count: 4,
            ..st("click")
        });
        bad(MacroStepSetting {
            count: 2,
            hold_ms: 100,
            ..st("click")
        });
        bad(MacroStepSetting {
            mods: "Ctrl+Hyper".into(),
            ..st("click")
        });
        bad(MacroStepSetting {
            mode: "planet".into(),
            ..st("move")
        });
        bad(MacroStepSetting {
            mode: "relative".into(),
            ..st("move")
        });
        bad(MacroStepSetting {
            x: MAX_COORD + 1,
            ..st("move")
        });
        bad(st("wheel"));
        bad(MacroStepSetting {
            amount: -(MAX_WHEEL + 1),
            ..st("wheel")
        });
        bad(st("wait"));
        bad(MacroStepSetting {
            ms: MAX_WAIT_MS + 1,
            ..st("wait")
        });
        bad(MacroStepSetting {
            value: " \"\" ".into(),
            ..st("run")
        });
        bad(st("snippet"));
        assert!(compile_steps(&[
            st("paste_plain"),
            MacroStepSetting {
                count: 0,
                ..st("loop_start")
            }
        ])
        .unwrap_err()
        .starts_with("手順 2: "));
        assert!(compile_steps(&[MacroStepSetting {
            count: MAX_LOOP_COUNT + 1,
            ..st("loop_start")
        }])
        .unwrap_err()
        .starts_with("手順 1: "));
    }

    #[test]
    fn count_limits() {
        assert!(compile_steps(&[]).is_err());
        let many = vec![st("paste_plain"); MAX_STEPS + 1];
        assert!(compile_steps(&many).unwrap_err().contains("200 個まで"));
        assert!(compile_steps(&many[..MAX_STEPS]).is_ok());
    }

    fn loop_start(count: u32) -> Step {
        Step::LoopStart { count }
    }

    #[test]
    fn loop_structure() {
        let ok = |steps: &[Step]| validate_steps(steps);
        assert!(ok(&[loop_start(2), key("A"), Step::LoopEnd]).is_ok());
        // 対応しない終わり
        assert!(ok(&[key("A"), Step::LoopEnd]).unwrap_err().starts_with("手順 2: "));
        // 終わりが無い
        assert!(ok(&[key("A"), loop_start(2), key("B")]).unwrap_err().starts_with("手順 2: "));
        // 中身が無い
        assert!(ok(&[key("A"), loop_start(2), Step::LoopEnd]).unwrap_err().starts_with("手順 2: "));
        // 3 重までは使える。4 重は不可
        let nested = |depth: usize| {
            let mut steps = vec![loop_start(2); depth];
            steps.push(key("A"));
            steps.extend(vec![Step::LoopEnd; depth]);
            steps
        };
        assert!(ok(&nested(3)).is_ok());
        let e = ok(&nested(4)).unwrap_err();
        assert!(e.starts_with("手順 4: ") && e.contains("3 重"), "{e}");
    }

    #[test]
    fn expansion_limits() {
        // 100 × 50 = 5000 は使える、それを超えると不可
        let steps = [loop_start(100), loop_start(50), key("A"), Step::LoopEnd, Step::LoopEnd];
        assert!(validate_steps(&steps).is_ok());
        assert_eq!(expand(&steps).len(), 5000);
        let steps = [loop_start(100), loop_start(50), key("A"), key("B"), Step::LoopEnd, Step::LoopEnd];
        assert!(validate_steps(&steps).unwrap_err().contains("10000 個"));
        // 大きなくり返しでも数え上げで計算し、展開は上限で打ち切る
        let steps = [loop_start(1000), loop_start(1000), loop_start(1000), key("A"), Step::LoopEnd, Step::LoopEnd, Step::LoopEnd];
        assert!(validate_steps(&steps).is_err());
        assert_eq!(expand(&steps).len(), MAX_EXPANDED_STEPS);
    }

    #[test]
    fn wait_limits() {
        assert_eq!(total_wait_ms(&[wait(500), key("A")]), 500);
        // くり返しの回数を掛ける。押したままの時間も数える
        let steps = [
            loop_start(10),
            wait(1000),
            Step::Key {
                hotkey: Hotkey::parse("A").unwrap(),
                hold_ms: 200,
            },
            Step::Click {
                button: MouseButton::Left,
                count: 1,
                hold_ms: 300,
                mods: Hotkey::NONE,
            },
            Step::LoopEnd,
            wait(100),
        ];
        assert_eq!(total_wait_ms(&steps), 15_100);
        assert!(validate_steps(&steps).is_ok());
        let steps = [loop_start(61), wait(1000), Step::LoopEnd];
        let e = validate_steps(&steps).unwrap_err();
        assert!(e.contains("61 秒") && e.contains("60 秒まで"), "{e}");
        assert!(validate_steps(&[loop_start(60), wait(1000), Step::LoopEnd]).is_ok());
    }

    #[test]
    fn expands_nested_loops() {
        let steps = [
            key("A"),
            loop_start(2),
            key("B"),
            loop_start(3),
            key("C"),
            Step::LoopEnd,
            Step::LoopEnd,
            key("D"),
        ];
        let names: Vec<String> = expand(&steps)
            .iter()
            .map(|s| match s {
                Step::Key { hotkey, .. } => hotkey.format(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(names.join(""), "ABCCCBCCCD");
        assert_eq!(loop_end_index(&steps, 1), Some(6));
        assert_eq!(loop_end_index(&steps, 3), Some(5));
        assert_eq!(loop_end_index(&steps, 0), None);
        assert_eq!(loop_end_index(&[loop_start(2), key("A")], 0), None);
        // 対応しない終わりは無視し、終わりの無いくり返しは最後までくり返す
        assert_eq!(expand(&[Step::LoopEnd, key("A")]), vec![key("A")]);
        assert_eq!(expand(&[loop_start(2), key("A")]), vec![key("A"), key("A")]);
    }

    #[test]
    fn describes_steps() {
        assert_eq!(describe_step(&click(MouseButton::Left, 2)), "クリック（左・ダブル）");
        assert_eq!(describe_step(&click(MouseButton::Right, 1)), "クリック（右）");
        assert_eq!(
            describe_step(&Step::Click {
                button: MouseButton::Left,
                count: 1,
                hold_ms: 1500,
                mods: parse_mods("shift+ctrl").unwrap()
            }),
            "クリック（左・Ctrl+Shift を押しながら・1.5 秒押したまま）"
        );
        assert_eq!(describe_step(&key("Ctrl+A")), "キー Ctrl+A");
        assert_eq!(
            describe_step(&Step::Key {
                hotkey: Hotkey::parse("Shift").unwrap(),
                hold_ms: 1000
            }),
            "キー Shift（1 秒押したまま）"
        );
        assert_eq!(
            describe_step(&Step::Text {
                text: "こんにちは".into(),
                paste: true
            }),
            "文字「こんにちは」を貼り付け"
        );
        assert_eq!(
            describe_step(&Step::Text {
                text: "1 行目\n2 行目".into(),
                paste: false
            }),
            "文字「1 行目…」を入力"
        );
        assert_eq!(describe_step(&wait(500)), "0.5 秒待つ");
        assert_eq!(describe_step(&wait(1250)), "1.25 秒待つ");
        assert_eq!(describe_step(&wait(2000)), "2 秒待つ");
        assert_eq!(describe_step(&loop_start(3)), "ここから 3 回くり返す");
        assert_eq!(describe_step(&Step::LoopEnd), "くり返しここまで");
        assert_eq!(
            describe_step(&Step::Move {
                mode: MoveMode::Window,
                x: 120,
                y: 40
            }),
            "マウスを (120, 40) へ動かす（ウィンドウ内）"
        );
        assert_eq!(
            describe_step(&Step::Move {
                mode: MoveMode::Relative,
                x: 10,
                y: -5
            }),
            "マウスを (+10, -5) だけ動かす"
        );
        assert_eq!(describe_step(&Step::Wheel { amount: 3 }), "ホイールを上へ 3 目盛り回す");
        assert_eq!(describe_step(&Step::Wheel { amount: -1 }), "ホイールを下へ 1 目盛り回す");
        assert_eq!(
            describe_step(&Step::Run {
                target: "notepad.exe".into(),
                args: String::new()
            }),
            "「notepad.exe」を開く"
        );
        assert_eq!(describe_step(&Step::Snippet("住所".into())), "定型文「住所」を貼り付け");
        assert_eq!(describe_step(&Step::CursorSave), "マウスの位置を覚える");
        // どの手順も空でない説明を持つ
        for step in all_kinds() {
            assert!(!describe_step(&step).is_empty());
        }
    }

    #[test]
    fn names() {
        for b in MouseButton::ALL {
            assert_eq!(MouseButton::from_name(&b.name().to_uppercase()), Some(b));
        }
        assert_eq!(MouseButton::from_name("thumb"), None);
        for m in MoveMode::ALL {
            assert_eq!(MoveMode::from_name(m.name()), Some(m));
        }
        assert_eq!(format_mods(&parse_mods(" win + RCtrl ").unwrap()), "Ctrl+Win");
        assert_eq!(parse_mods("").unwrap(), Hotkey::NONE);
        assert!(parse_mods("Ctrl+").is_err());
        assert!(parse_mods("A").is_err());
        assert_eq!(format_seconds(0), "0");
        assert_eq!(format_seconds(50), "0.05");
        assert_eq!(format_seconds(60_000), "60");
    }

    // --- 記録 ---

    fn down(vk: u32, time_ms: u32) -> RecordedEvent {
        RecordedEvent::KeyDown { vk, time_ms }
    }

    fn up(vk: u32, time_ms: u32) -> RecordedEvent {
        RecordedEvent::KeyUp { vk, time_ms }
    }

    fn tap(vk: u32, time_ms: u32) -> [RecordedEvent; 2] {
        [down(vk, time_ms), up(vk, time_ms + 30)]
    }

    fn mdown(button: MouseButton, x: i32, y: i32, time_ms: u32) -> RecordedEvent {
        RecordedEvent::MouseDown { button, x, y, time_ms }
    }

    fn mup(button: MouseButton, x: i32, y: i32, time_ms: u32) -> RecordedEvent {
        RecordedEvent::MouseUp { button, x, y, time_ms }
    }

    fn rec(events: &[RecordedEvent]) -> Vec<Step> {
        events_to_steps(events, RecordOptions::default())
    }

    const LCTRL: u32 = 0xA2;
    const LSHIFT: u32 = 0xA0;

    #[test]
    fn records_combos_as_one_key() {
        let steps = rec(&[down(LCTRL, 0), down(0x41, 50), up(0x41, 80), up(LCTRL, 100)]);
        assert_eq!(steps, vec![key("Ctrl+A")]);
        // Ctrl を押したまま A と C
        let steps = rec(&[
            down(LCTRL, 0),
            down(0x41, 50),
            up(0x41, 80),
            down(0x43, 120),
            up(0x43, 150),
            up(LCTRL, 200),
        ]);
        assert_eq!(steps, vec![key("Ctrl+A"), key("Ctrl+C")]);
        // 押し続けて繰り返し届いた修飾キーは数えない
        let steps = rec(&[down(LCTRL, 0), down(LCTRL, 30), down(LCTRL, 60), down(0x56, 90), up(0x56, 100), up(LCTRL, 110)]);
        assert_eq!(steps, vec![key("Ctrl+V")]);
    }

    #[test]
    fn records_modifier_alone() {
        assert_eq!(rec(&[down(LCTRL, 0), up(LCTRL, 50)]), vec![key("LCtrl")]);
        // Ctrl を押したまま Shift だけ
        assert_eq!(
            rec(&[down(LCTRL, 0), down(LSHIFT, 20), up(LCTRL, 40), up(LSHIFT, 60)]),
            vec![key("Ctrl+LShift")]
        );
        // 修飾キーを押したままクリックしたときは、修飾キーだけの手順にしない
        let steps = rec(&[
            down(LCTRL, 0),
            mdown(MouseButton::Left, 5, 5, 20),
            mup(MouseButton::Left, 5, 5, 60),
            up(LCTRL, 80),
        ]);
        assert_eq!(
            steps,
            vec![Step::Click {
                button: MouseButton::Left,
                count: 1,
                hold_ms: 0,
                mods: parse_mods("Ctrl").unwrap()
            }]
        );
    }

    #[test]
    fn records_typing_as_text() {
        let mut events = Vec::new();
        // "Hi, 2." を打つ（H は Shift を押しながら）
        events.extend([down(LSHIFT, 0), down(0x48, 10), up(0x48, 30), up(LSHIFT, 40)]);
        events.extend(tap(0x49, 60));
        events.extend(tap(0xBC, 100));
        events.extend(tap(0x20, 140));
        events.extend(tap(0x32, 180));
        events.extend(tap(0xBE, 220));
        // Enter は文字にしない
        events.extend(tap(0x0D, 260));
        assert_eq!(
            rec(&events),
            vec![
                Step::Text {
                    text: "Hi, 2.".into(),
                    paste: false
                },
                key("Enter")
            ]
        );
        // まとめない設定
        let steps = events_to_steps(
            &events,
            RecordOptions {
                merge_text: false,
                ..RecordOptions::default()
            },
        );
        assert_eq!(steps[0], key("Shift+H"));
        assert_eq!(steps.len(), 7);
        // 1 文字だけならキーのまま
        assert_eq!(rec(&tap(0x41, 0)), vec![key("A")]);
        // 配列で文字が違う記号（; など）や Shift+数字はキーのまま
        let steps = rec(&[tap(0x41, 0), tap(0xBA, 40), tap(0x42, 80)].concat());
        assert_eq!(steps, vec![key("A"), key("Semicolon"), key("B")]);
        let steps = rec(&[tap(0x41, 0), [down(LSHIFT, 30), down(0x31, 40)], [up(0x31, 50), up(LSHIFT, 60)]].concat());
        assert_eq!(steps, vec![key("A"), key("Shift+1")]);
    }

    #[test]
    fn records_waits() {
        // 間が 300 ミリ秒を超えたら待つ（50 ミリ秒単位）
        let steps = rec(&[tap(0x70, 0), tap(0x71, 30 + 1234), tap(0x72, 30 + 1234 + 30 + 200)].concat());
        assert_eq!(steps, vec![key("F1"), wait(1250), key("F2"), key("F3")]);
        // 長い間は 10 秒まで
        let steps = rec(&[tap(0x70, 0), tap(0x71, 60_000)].concat());
        assert_eq!(steps, vec![key("F1"), wait(10_000), key("F2")]);
        // 文字の途中で間が空いたら、そこで分ける
        let steps = rec(&[tap(0x41, 0), tap(0x42, 40), tap(0x43, 1000), tap(0x44, 1040)].concat());
        assert_eq!(
            steps,
            vec![
                Step::Text {
                    text: "ab".into(),
                    paste: false
                },
                wait(950),
                Step::Text {
                    text: "cd".into(),
                    paste: false
                }
            ]
        );
    }

    #[test]
    fn records_clicks() {
        use MouseButton::{Left, Right};
        // ダブルクリック・トリプルクリック
        let double = [
            mdown(Left, 100, 100, 0),
            mup(Left, 100, 100, 50),
            mdown(Left, 101, 99, 150),
            mup(Left, 101, 99, 200),
        ];
        assert_eq!(rec(&double), vec![click(Left, 2)]);
        let triple = [
            double.as_slice(),
            &[mdown(Left, 102, 100, 300), mup(Left, 102, 100, 350)],
        ]
        .concat();
        assert_eq!(rec(&triple), vec![click(Left, 3)]);
        // 4 回目は新しいクリック
        let four = [triple.as_slice(), &[mdown(Left, 102, 100, 450), mup(Left, 102, 100, 500)]].concat();
        assert_eq!(rec(&four), vec![click(Left, 3), click(Left, 1)]);
        // 離れた位置・遅い・違うボタンはまとめない
        let far = [mdown(Left, 0, 0, 0), mup(Left, 0, 0, 50), mdown(Left, 10, 0, 100), mup(Left, 10, 0, 150)];
        assert_eq!(rec(&far), vec![click(Left, 1), click(Left, 1)]);
        let slow = [mdown(Left, 0, 0, 0), mup(Left, 0, 0, 50), mdown(Left, 0, 0, 500), mup(Left, 0, 0, 550)];
        assert_eq!(rec(&slow), vec![click(Left, 1), wait(450), click(Left, 1)]);
        let other = [mdown(Left, 0, 0, 0), mup(Left, 0, 0, 50), mdown(Right, 0, 0, 100), mup(Right, 0, 0, 150)];
        assert_eq!(rec(&other), vec![click(Left, 1), click(Right, 1)]);
        // 押したまま
        let hold = [mdown(Left, 0, 0, 0), mup(Left, 0, 0, 1010)];
        assert_eq!(
            rec(&hold),
            vec![Step::Click {
                button: Left,
                count: 1,
                hold_ms: 1000,
                mods: Hotkey::NONE
            }]
        );
        // 離さずに終わったクリックも 1 回のクリック
        assert_eq!(rec(&[mdown(Right, 0, 0, 0)]), vec![click(Right, 1)]);
        // 押していないボタンを離しただけなら何もしない
        assert!(rec(&[mup(Left, 0, 0, 0)]).is_empty());
    }

    #[test]
    fn records_positions_when_asked() {
        use MouseButton::Left;
        let events = [
            mdown(Left, 100, 200, 0),
            mup(Left, 100, 200, 50),
            mdown(Left, 100, 200, 100),
            mup(Left, 100, 200, 150),
            mdown(Left, 500, 600, 1000),
            mup(Left, 500, 600, 1050),
        ];
        let steps = events_to_steps(
            &events,
            RecordOptions {
                include_positions: true,
                ..RecordOptions::default()
            },
        );
        assert_eq!(
            steps,
            vec![
                Step::Move {
                    mode: MoveMode::Screen,
                    x: 100,
                    y: 200
                },
                click(Left, 2),
                wait(850),
                Step::Move {
                    mode: MoveMode::Screen,
                    x: 500,
                    y: 600
                },
                click(Left, 1),
            ]
        );
    }

    #[test]
    fn records_skip_unknown_keys_and_keep_valid() {
        // 0xE5（IME の処理中）や 0xFF は飛ばす。半角/全角は Kanji にそろえる
        let steps = rec(&[tap(0xE5, 0), tap(0xF3, 40), tap(0xFF, 80)].concat());
        assert_eq!(steps, vec![key("Kanji")]);
        // 記録から作った手順は、そのまま検証を通る
        let events = [
            [down(LCTRL, 0), down(0x41, 10)],
            [up(0x41, 20), up(LCTRL, 30)],
            [mdown(MouseButton::Left, 0, 0, 2000), mup(MouseButton::Left, 0, 0, 2050)],
        ]
        .concat();
        let steps = rec(&events);
        let settings: Vec<_> = steps.iter().map(Step::to_setting).collect();
        assert_eq!(compile_steps(&settings).unwrap(), steps);
    }
}

// ---- 実行の補助（macro_exec が使う）----
//
// マクロを実行するときの判断のうち、Win32 API に触れないもの。実際の実行は
// [`crate::macro_exec`] が行う。

/// 実行にかかってよい時間の上限（ミリ秒）。待ち時間の合計は [`MAX_TOTAL_MS`] までに検証して
/// あるが、貼り付けの確かめや、応答しないアプリを待つ時間がそれに加わるので、少し余裕を持たせる。
pub const RUN_TIME_LIMIT_MS: u64 = MAX_TOTAL_MS + 30_000;

/// くり返しを展開せずに、実行する手順を順に指す（くり返しの印そのものは指さない）。
///
/// 指す順は [`expand`] と同じ（対応しない「くり返しここまで」は飛ばし、終わりの無いくり返しは
/// 最後までをくり返す）。展開した手順の数の上限はここでは見ないので、実行する側で数える。
#[derive(Debug, Default)]
pub struct StepWalker {
    /// 次に見る位置。
    pc: usize,
    /// 実行中のくり返し（始まりの位置, 終わりの位置, 残りの回数）。内側が後ろ。
    loops: Vec<(usize, usize, u32)>,
}

impl StepWalker {
    pub fn new() -> StepWalker {
        StepWalker::default()
    }

    /// 次に実行する手順の位置。終わりなら `None`。
    pub fn next(&mut self, steps: &[Step]) -> Option<usize> {
        loop {
            let at_end = self.pc >= steps.len();
            if at_end && self.loops.is_empty() {
                return None;
            }
            // 終わりの無いくり返しは、手順の最後を終わりとみなす。
            if at_end || matches!(steps[self.pc], Step::LoopEnd) {
                match self.loops.last_mut() {
                    Some((start, end, remaining)) if at_end || *end == self.pc => {
                        if *remaining > 0 {
                            *remaining -= 1;
                            self.pc = *start + 1;
                        } else {
                            self.pc = *end + 1;
                            self.loops.pop();
                        }
                    }
                    // 対応する始まりの無い「くり返しここまで」は飛ばす。
                    _ => self.pc += 1,
                }
                continue;
            }
            match &steps[self.pc] {
                Step::LoopStart { count } => {
                    let end = loop_end_index(steps, self.pc).unwrap_or(steps.len());
                    if *count == 0 {
                        self.pc = end + 1;
                    } else {
                        self.loops.push((self.pc, end, count - 1));
                        self.pc += 1;
                    }
                }
                _ => {
                    self.pc += 1;
                    return Some(self.pc - 1);
                }
            }
        }
    }
}

/// 位置を、左上 `(left, top)`・幅 `width`・高さ `height` の四角の中に収める（端の画素まで）。
/// 幅や高さが 0 以下なら、そのまま返す（画面の大きさを調べられなかったとき）。
pub fn clamp_point(point: (i32, i32), left: i32, top: i32, width: i32, height: i32) -> (i32, i32) {
    if width <= 0 || height <= 0 {
        return point;
    }
    let right = left.saturating_add(width - 1);
    let bottom = top.saturating_add(height - 1);
    (point.0.clamp(left, right), point.1.clamp(top, bottom))
}

/// マウスを動かす先（画面の位置。画面の中に収める前）。`current` は今のマウスの位置、
/// `window_origin` は前面のウィンドウの左上。必要なものが分からなければ `None`。
pub fn move_destination(
    mode: MoveMode,
    x: i32,
    y: i32,
    current: Option<(i32, i32)>,
    window_origin: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    let offset = |base: (i32, i32)| (base.0.saturating_add(x), base.1.saturating_add(y));
    match mode {
        MoveMode::Screen => Some((x, y)),
        MoveMode::Window => window_origin.map(offset),
        MoveMode::Relative => current.map(offset),
    }
}

/// ホイール 1 目盛りの量（Windows の `WHEEL_DELTA`）。
pub const WHEEL_NOTCH: i32 = 120;

/// ホイールを `amount` 目盛り回す入力の、1 回ずつの量（正は上・奥へ）。1 目盛りずつに分けて
/// 送る（大きな量を一度に送ると、1 目盛り分しか動かないアプリがある）。
pub fn wheel_deltas(amount: i32) -> Vec<i32> {
    let amount = amount.clamp(-MAX_WHEEL, MAX_WHEEL);
    let step = if amount > 0 { WHEEL_NOTCH } else { -WHEEL_NOTCH };
    vec![step; amount.unsigned_abs() as usize]
}

/// 続けてクリックするときの、ボタンを離してから次に押すまでの間（ミリ秒）。
/// ダブルクリックと認められる間隔（`double_click_ms`）の 4 分の 1 以下で、30 ミリ秒まで。
pub fn click_gap_ms(double_click_ms: u32) -> u32 {
    (double_click_ms / 4).clamp(1, 30)
}

#[cfg(test)]
mod exec_tests {
    use super::*;

    fn wait(ms: u32) -> Step {
        Step::Wait { ms }
    }

    fn hold(ms: u32) -> Step {
        Step::Key {
            hotkey: Hotkey::parse("A").unwrap(),
            hold_ms: ms,
        }
    }

    #[test]
    fn fit_waits_keeps_short_recordings() {
        let mut steps = vec![wait(10_000), hold(500), wait(2_000)];
        let before = steps.clone();
        assert!(!fit_waits(&mut steps, MAX_TOTAL_MS));
        assert_eq!(steps, before);
    }

    #[test]
    fn fit_waits_shrinks_waits_to_the_budget() {
        // 90 秒ぶんの待ちと、1 秒の押したまま
        let mut steps: Vec<Step> = (0..9).flat_map(|_| [wait(10_000), hold(0)]).collect();
        steps.push(hold(1_000));
        assert!(fit_waits(&mut steps, MAX_TOTAL_MS));
        assert!(total_wait_ms(&steps) <= MAX_TOTAL_MS);
        assert!(validate_steps(&steps).is_ok());
        // 押したままの時間はそのまま、待ちは同じ割合で縮む
        assert_eq!(steps.last(), Some(&hold(1_000)));
        assert!(steps.iter().all(|s| *s != wait(10_000)));
        assert_eq!(steps.iter().filter(|s| matches!(s, Step::Wait { .. })).count(), 9);
    }

    #[test]
    fn fit_waits_drops_waits_when_holds_alone_are_too_long() {
        let mut steps = vec![wait(5_000), hold(8_000), wait(1), hold(4_000)];
        assert!(fit_waits(&mut steps, 6_000));
        assert_eq!(steps, vec![hold(4_000), hold(2_000)]);
        // 縮めて 0 になった待ちは除く
        let mut steps = vec![wait(1), wait(10_000)];
        assert!(fit_waits(&mut steps, 5_000));
        assert_eq!(steps, vec![wait(4_999)]);
    }

    #[test]
    fn huge_negative_numbers_do_not_overflow() {
        let mut setting = MacroStepSetting {
            r#type: "move".into(),
            x: i32::MIN,
            y: 1,
            ..Default::default()
        };
        assert!(Step::from_setting(&setting).is_err());
        setting.x = -MAX_COORD;
        assert!(Step::from_setting(&setting).is_ok());
        let wheel = MacroStepSetting {
            r#type: "wheel".into(),
            amount: i32::MIN,
            ..Default::default()
        };
        assert!(Step::from_setting(&wheel).is_err());
    }

    fn walk_all(steps: &[Step]) -> Vec<Step> {
        let mut walker = StepWalker::new();
        let mut out = Vec::new();
        while let Some(i) = walker.next(steps) {
            out.push(steps[i].clone());
            assert!(out.len() < 100_000, "終わらない");
        }
        out
    }

    #[test]
    fn walker_matches_expand() {
        let cases = vec![
            vec![wait(1), wait(2)],
            vec![Step::LoopStart { count: 3 }, wait(1), Step::LoopEnd, wait(2)],
            vec![
                wait(9),
                Step::LoopStart { count: 2 },
                wait(1),
                Step::LoopStart { count: 3 },
                wait(2),
                Step::LoopEnd,
                wait(3),
                Step::LoopEnd,
                wait(4),
            ],
            // 対応しない終わり・終わりの無いくり返し
            vec![wait(1), Step::LoopEnd, wait(2)],
            vec![Step::LoopStart { count: 2 }, wait(1), Step::LoopStart { count: 2 }, wait(2)],
            vec![Step::LoopStart { count: 1 }, wait(1), Step::LoopEnd],
            vec![Step::LoopStart { count: 0 }, wait(1), Step::LoopEnd, wait(2)],
            vec![],
        ];
        for steps in cases {
            assert_eq!(walk_all(&steps), expand(&steps), "{steps:?}");
        }
    }

    #[test]
    fn walker_counts_nested_loops() {
        let steps = vec![
            Step::LoopStart { count: 10 },
            Step::LoopStart { count: 10 },
            wait(1),
            Step::LoopEnd,
            Step::LoopEnd,
        ];
        assert_eq!(walk_all(&steps).len(), 100);
    }

    #[test]
    fn clamp_point_keeps_inside() {
        // 左のモニターが負の位置にある仮想画面。
        let (l, t, w, h) = (-1920, 0, 3840, 1080);
        assert_eq!(clamp_point((100, 100), l, t, w, h), (100, 100));
        assert_eq!(clamp_point((-5000, -10), l, t, w, h), (-1920, 0));
        assert_eq!(clamp_point((5000, 5000), l, t, w, h), (1919, 1079));
        // 大きさが分からないときは、そのまま。
        assert_eq!(clamp_point((5000, -5), 0, 0, 0, 0), (5000, -5));
    }

    #[test]
    fn move_destination_by_mode() {
        let cur = Some((500, 400));
        let win = Some((100, 50));
        assert_eq!(move_destination(MoveMode::Screen, 10, 20, cur, win), Some((10, 20)));
        assert_eq!(move_destination(MoveMode::Window, 10, 20, cur, win), Some((110, 70)));
        assert_eq!(move_destination(MoveMode::Relative, -10, 20, cur, win), Some((490, 420)));
        assert_eq!(move_destination(MoveMode::Window, 10, 20, cur, None), None);
        assert_eq!(move_destination(MoveMode::Relative, 10, 20, None, win), None);
        assert_eq!(move_destination(MoveMode::Screen, 10, 20, None, None), Some((10, 20)));
    }

    #[test]
    fn wheel_deltas_one_notch_each() {
        assert_eq!(wheel_deltas(3), vec![120, 120, 120]);
        assert_eq!(wheel_deltas(-2), vec![-120, -120]);
        assert!(wheel_deltas(0).is_empty());
        assert_eq!(wheel_deltas(10_000).len(), MAX_WHEEL as usize);
    }

    #[test]
    fn click_gap_inside_double_click_time() {
        assert_eq!(click_gap_ms(500), 30);
        assert_eq!(click_gap_ms(100), 25);
        assert_eq!(click_gap_ms(0), 1);
        assert_eq!(click_gap_ms(5000), 30);
    }
}

// ---- 画面の補助（macro_window が使う）----
//
// 手順の編集画面（[`crate::macro_window`]）で使う、Win32 に触れない判断をまとめる。
// 手順の初期値、一覧の字下げ、手順の追加・複製・削除・移動（くり返しの組を崩さないように）、
// 入力欄の数の読み取り。

/// 手順の種類（settings.json の名前, 画面に出す名前）。手順の編集画面の「追加」もこの順に並べる。
pub const STEP_KINDS: [(&str, &str); 13] = [
    ("key", "キー"),
    ("text", "文字"),
    ("click", "クリック"),
    ("move", "マウスを動かす"),
    ("wheel", "ホイール"),
    ("wait", "待つ"),
    ("run", "プログラムを開く"),
    ("snippet", "定型文を貼り付け"),
    ("paste_plain", "書式なしで貼り付け"),
    ("cursor_save", "カーソル位置を覚える"),
    ("cursor_restore", "カーソル位置に戻す"),
    ("loop_start", "くり返し（ここから）"),
    ("loop_end", "くり返し（ここまで）"),
];

/// 手順の種類を、比べやすい形（小文字・前後の空白なし）で返す。
pub fn step_kind(setting: &MacroStepSetting) -> String {
    setting.r#type.trim().to_ascii_lowercase()
}

/// 手順の種類の、画面に出す名前（知らない種類はそのまま）。
pub fn kind_label(kind: &str) -> &str {
    STEP_KINDS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(kind.trim()))
        .map_or(kind, |(_, label)| label)
}

/// 「追加」で入れる手順の初期値。文字・開くもの・定型文の名前は空にしておく（書いてもらう）。
pub fn default_step(kind: &str) -> MacroStepSetting {
    let base = MacroStepSetting {
        r#type: kind.to_string(),
        ..Default::default()
    };
    match kind {
        "key" => MacroStepSetting {
            value: "Enter".into(),
            ..base
        },
        "text" => MacroStepSetting {
            input: "paste".into(),
            ..base
        },
        "click" => MacroStepSetting {
            button: "left".into(),
            count: 1,
            ..base
        },
        "move" => MacroStepSetting {
            mode: "screen".into(),
            ..base
        },
        "wheel" => MacroStepSetting { amount: -3, ..base },
        "wait" => MacroStepSetting { ms: 500, ..base },
        "loop_start" => MacroStepSetting { count: 2, ..base },
        _ => base,
    }
}

/// 一覧に出すときの字下げの深さ（くり返しの中ほど深い）。「ここまで」は「ここから」と同じ深さ。
pub fn step_depths(steps: &[MacroStepSetting]) -> Vec<usize> {
    let mut depth = 0usize;
    steps
        .iter()
        .map(|step| match step_kind(step).as_str() {
            "loop_start" => {
                depth += 1;
                depth - 1
            }
            "loop_end" => {
                depth = depth.saturating_sub(1);
                depth
            }
            _ => depth,
        })
        .collect()
}

/// 一覧の 1 行（例 `3. 　　キー Ctrl+A`）。読めない手順には印を付ける。
pub fn step_row(number: usize, depth: usize, setting: &MacroStepSetting) -> String {
    let text = match Step::from_setting(setting) {
        Ok(step) => describe_step(&step),
        Err(_) => format!("［誤りあり］{}", kind_label(&setting.r#type)),
    };
    format!("{number}. {}{text}", "　　".repeat(depth))
}

/// 一覧のすべての行。
pub fn step_rows(steps: &[MacroStepSetting]) -> Vec<String> {
    steps
        .iter()
        .zip(step_depths(steps))
        .enumerate()
        .map(|(i, (step, depth))| step_row(i + 1, depth, step))
        .collect()
}

/// `index` のくり返しの印（「ここから」か「ここまで」）と組になる印の位置。組が無ければ `None`。
pub fn matching_loop(steps: &[MacroStepSetting], index: usize) -> Option<usize> {
    let kind = step_kind(steps.get(index)?);
    let mut depth = 0usize;
    match kind.as_str() {
        "loop_start" => {
            for (i, step) in steps.iter().enumerate().skip(index) {
                match step_kind(step).as_str() {
                    "loop_start" => depth += 1,
                    "loop_end" => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        "loop_end" => {
            for i in (0..=index).rev() {
                match step_kind(&steps[i]).as_str() {
                    "loop_end" => depth += 1,
                    "loop_start" => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        _ => None,
    }
}

/// くり返しの「ここから」と「ここまで」がすべて組になっているか。
fn loops_balanced(steps: &[MacroStepSetting]) -> bool {
    let mut depth = 0usize;
    for step in steps {
        match step_kind(step).as_str() {
            "loop_start" => depth += 1,
            "loop_end" => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            _ => {}
        }
    }
    depth == 0
}

/// `at` の位置（長さを超えるときは最後）に手順を入れる。[`MAX_STEPS`] を超える分は入れない。
/// 入れた数を返す。
pub fn insert_steps(steps: &mut Vec<MacroStepSetting>, at: usize, new: Vec<MacroStepSetting>) -> usize {
    let room = MAX_STEPS.saturating_sub(steps.len());
    let at = at.min(steps.len());
    let new: Vec<_> = new.into_iter().take(room).collect();
    let count = new.len();
    steps.splice(at..at, new);
    count
}

/// `index` の手順を複製して、すぐ下に入れる。くり返しの印なら、組になる印までをまとめて
/// 複製し、その組の下に入れる。入れた先頭の位置を返す（上限を超えるときは何もせず `None`）。
pub fn duplicate_step(steps: &mut Vec<MacroStepSetting>, index: usize) -> Option<usize> {
    steps.get(index)?;
    let (first, last) = match matching_loop(steps, index) {
        Some(other) => (index.min(other), index.max(other)),
        None => (index, index),
    };
    let block: Vec<_> = steps[first..=last].to_vec();
    if steps.len() + block.len() > MAX_STEPS {
        return None;
    }
    steps.splice(last + 1..last + 1, block);
    Some(last + 1)
}

/// `index` の手順を消す。くり返しの印なら、組になる印も消す（中の手順は残す）。
/// 消したあとに選ぶ位置を返す（空になったら `None`）。
pub fn delete_step(steps: &mut Vec<MacroStepSetting>, index: usize) -> Option<usize> {
    if index >= steps.len() {
        return None;
    }
    let mut removed = vec![index];
    removed.extend(matching_loop(steps, index));
    removed.sort_unstable();
    for i in removed.iter().rev() {
        steps.remove(*i);
    }
    if steps.is_empty() {
        return None;
    }
    let above = removed.iter().filter(|i| **i < index).count();
    Some((index - above).min(steps.len() - 1))
}

/// `index` の手順を 1 つ上（`up`）か下へ動かし、動かした先の位置を返す。端にあるときや、
/// くり返しの組が崩れる（「ここまで」が「ここから」より上になる）ときは動かさずに `None`。
pub fn move_step(steps: &mut [MacroStepSetting], index: usize, up: bool) -> Option<usize> {
    let to = if up { index.checked_sub(1)? } else { index + 1 };
    if index >= steps.len() || to >= steps.len() {
        return None;
    }
    let before = loops_balanced(steps);
    steps.swap(index, to);
    if before && !loops_balanced(steps) {
        steps.swap(index, to);
        return None;
    }
    Some(to)
}

/// `index` の手順の種類を変える（内容は新しい種類の初期値にする）。くり返しの印は組が崩れるので、
/// 変える前も変えた後も対象にしない。変えたら真。
pub fn change_kind(steps: &mut [MacroStepSetting], index: usize, kind: &str) -> bool {
    let Some(step) = steps.get_mut(index) else {
        return false;
    };
    let old = step_kind(step);
    if old == kind || is_loop_kind(&old) || is_loop_kind(kind) {
        return false;
    }
    *step = default_step(kind);
    true
}

/// くり返しの印（「ここから」「ここまで」）か。
pub fn is_loop_kind(kind: &str) -> bool {
    matches!(kind, "loop_start" | "loop_end")
}

/// 「元に戻す」で戻れる回数。
const MAX_UNDO: usize = 50;

/// 「元に戻す」のための、変える前の手順と、そのとき選んでいた位置の控え。
#[derive(Debug, Default)]
pub struct History {
    entries: Vec<(Vec<MacroStepSetting>, Option<usize>)>,
    /// 続けて書き換えている手順の位置（1 文字ごとではなく、まとめて 1 回で戻す）。
    editing: Option<usize>,
}

impl History {
    /// 追加・削除・移動などをした。`before` は変える前の手順。
    pub fn record(&mut self, before: Vec<MacroStepSetting>, select: Option<usize>) {
        self.editing = None;
        self.entries.push((before, select));
        if self.entries.len() > MAX_UNDO {
            self.entries.remove(0);
        }
    }

    /// `index` の手順の内容を書き換える前に呼ぶ。同じ手順を続けて書き換えている間は、
    /// はじめの 1 回だけ控える。
    pub fn before_edit(&mut self, steps: &[MacroStepSetting], index: usize) {
        if self.editing != Some(index) {
            self.record(steps.to_vec(), Some(index));
            self.editing = Some(index);
        }
    }

    /// 選んでいる手順が変わった（次の書き換えは、別の 1 回として控える）。
    pub fn end_edit(&mut self) {
        self.editing = None;
    }

    /// 1 つ前の手順と、選ぶ位置を取り出す。
    pub fn undo(&mut self) -> Option<(Vec<MacroStepSetting>, Option<usize>)> {
        self.editing = None;
        self.entries.pop()
    }

    pub fn can_undo(&self) -> bool {
        !self.entries.is_empty()
    }
}

/// 記録の間に画面の隅へ出す文。`elapsed_ms` は始めてからの時間、`limit_ms` は記録の上限。
pub fn recording_notice(elapsed_ms: u32, limit_ms: u32) -> String {
    let left = limit_ms.saturating_sub(elapsed_ms).div_ceil(1000);
    format!("記録中。Pause で終了（残り {left} 秒）")
}

/// テスト実行の様子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestState {
    /// 始まるのを待っている（入力先を選んでもらう時間を含む）。
    Waiting,
    Running,
    Finished,
    /// しばらく待っても始まらなかった。
    NotStarted,
}

/// テスト実行の様子を、一定の間隔（[`TEST_WATCH_MS`]）で見張る。
#[derive(Debug, Default)]
pub struct TestWatch {
    /// 実行が見えないまま、または見えてから数えた回数。
    ticks: u32,
    seen: bool,
}

/// [`TestWatch::tick`] を呼ぶ間隔（ミリ秒）。
pub const TEST_WATCH_MS: u32 = 100;
/// 始まらないとみなすまでの時間。
const TEST_START_LIMIT_MS: u32 = 5000;

impl TestWatch {
    /// `running` は実行中か（始める前の待ち `delay_ms` も実行中に含まれる）。
    pub fn tick(&mut self, running: bool, delay_ms: u32) -> TestState {
        if running && !self.seen {
            self.seen = true;
            self.ticks = 0;
        }
        self.ticks = self.ticks.saturating_add(1);
        let elapsed = self.ticks.saturating_mul(TEST_WATCH_MS);
        match (self.seen, running) {
            (true, true) if elapsed > delay_ms => TestState::Running,
            (true, false) => TestState::Finished,
            (false, _) if elapsed >= TEST_START_LIMIT_MS => TestState::NotStarted,
            _ => TestState::Waiting,
        }
    }
}

/// 定型文を選ぶ欄の選択肢（表示, 手順に入れる名前）と、選んでおく位置を作る。
///
/// `names` は定型文の一覧に出る名前、`current` は手順に書かれている名前、`found` はその名前で
/// 見つかった定型文の、一覧に出る名前。見つからない名前も、消えたことが分かるように並べる。
pub fn snippet_choices(
    names: &[String],
    current: &str,
    found: Option<&str>,
) -> (Vec<(String, String)>, Option<usize>) {
    let mut choices: Vec<(String, String)> = Vec::new();
    for name in names {
        // 同じ名前は先のものだけが使われるので、1 つだけ出す。
        if !choices.iter().any(|(_, value)| value == name) {
            choices.push((name.clone(), name.clone()));
        }
    }
    let current = current.trim();
    if current.is_empty() {
        return (choices, None);
    }
    if let Some(index) = found.and_then(|f| choices.iter().position(|(_, value)| value == f)) {
        // 書かれている名前（グループを省いた名前など）は、選び直すまでそのまま残す。
        choices[index].1 = current.to_string();
        return (choices, Some(index));
    }
    choices.push((format!("{current}（見つかりません）"), current.to_string()));
    let last = choices.len() - 1;
    (choices, Some(last))
}

/// 全角の数字や記号を半角にそろえる（数の入力欄に日本語入力のまま打った場合に備える）。
fn ascii_number(text: &str) -> String {
    text.trim()
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
            '．' => '.',
            '－' | '−' => '-',
            '＋' => '+',
            other => other,
        })
        .collect()
}

/// ミリ秒の欄を読む（空なら 0）。0〜`max` の整数でなければ `None`。
pub fn parse_ms(text: &str, max: u32) -> Option<u32> {
    let text = ascii_number(text);
    if text.is_empty() {
        return Some(0);
    }
    text.parse::<u32>().ok().filter(|v| *v <= max)
}

/// 秒の欄（`1`、`0.5`、`1.25` など。小数は 3 桁まで）を読み、ミリ秒にする。読めなければ `None`。
pub fn parse_seconds(text: &str) -> Option<u32> {
    let text = ascii_number(text);
    let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 3
    {
        return None;
    }
    let whole: u32 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let frac: u32 = format!("{frac:0<3}").parse().ok()?;
    whole.checked_mul(1000)?.checked_add(frac)
}

/// 符号付きの整数の欄を読む（空は `None`）。
pub fn parse_int(text: &str) -> Option<i32> {
    ascii_number(text).parse::<i32>().ok()
}

/// [`compile_steps`] の誤り（`手順 3: ...`）から、誤りのある手順の位置（0 から）を取り出す。
pub fn error_step_index(message: &str) -> Option<usize> {
    let rest = message.strip_prefix("手順 ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if !rest[digits.len()..].starts_with(':') {
        return None;
    }
    digits.parse::<usize>().ok()?.checked_sub(1)
}

/// 読める手順だけで数えた、待ち時間の合計（ミリ秒）。
fn settings_wait_ms(steps: &[MacroStepSetting]) -> u64 {
    let parsed: Vec<Step> = steps.iter().filter_map(|s| Step::from_setting(s).ok()).collect();
    total_wait_ms(&parsed)
}

/// 手順の編集画面の下に出す 1 行（例 `手順 5 / 200・待ち時間の合計 1.5 秒（上限 60 秒）`）。
pub fn editor_summary(steps: &[MacroStepSetting]) -> String {
    format!(
        "手順 {} / {MAX_STEPS}・待ち時間の合計 {} 秒（上限 {} 秒）",
        steps.len(),
        format_seconds(settings_wait_ms(steps)),
        format_seconds(MAX_TOTAL_MS)
    )
}

/// キー割り当て画面に出す手順のまとめ（例 `5 手順（合計の待ち時間 1.5 秒）`）。
pub fn steps_summary(steps: &[MacroStepSetting]) -> String {
    if steps.is_empty() {
        return "手順がありません（「手順を編集...」で入れます）".into();
    }
    format!(
        "{} 手順（合計の待ち時間 {} 秒）",
        steps.len(),
        format_seconds(settings_wait_ms(steps))
    )
}

#[cfg(test)]
mod editor_tests {
    use super::*;

    fn kinds(steps: &[MacroStepSetting]) -> Vec<String> {
        steps.iter().map(step_kind).collect()
    }

    fn list(kinds: &[&str]) -> Vec<MacroStepSetting> {
        kinds.iter().map(|k| default_step(k)).collect()
    }

    #[test]
    fn defaults_are_known_kinds() {
        for (kind, label) in STEP_KINDS {
            let step = default_step(kind);
            assert_eq!(step.r#type, kind);
            assert_eq!(kind_label(kind), label);
            // 書いてもらう欄のあるもの以外は、そのまま使える
            let ok = Step::from_setting(&step).is_ok();
            assert_eq!(ok, !matches!(kind, "text" | "run" | "snippet"), "{kind}");
        }
        assert_eq!(kind_label("fly"), "fly");
        assert_eq!(kind_label(" KEY "), "キー");
    }

    #[test]
    fn rows_are_indented() {
        let steps = list(&["key", "loop_start", "wait", "loop_start", "key", "loop_end", "loop_end", "text"]);
        assert_eq!(step_depths(&steps), vec![0, 0, 1, 1, 2, 1, 0, 0]);
        let rows = step_rows(&steps);
        assert_eq!(rows[0], "1. キー Enter");
        assert_eq!(rows[2], "3. 　　0.5 秒待つ");
        assert_eq!(rows[4], "5. 　　　　キー Enter");
        assert_eq!(rows[6], "7. くり返しここまで");
        assert_eq!(rows[7], "8. ［誤りあり］文字");
        // 組にならない「ここまで」があっても字下げは 0 より浅くならない
        assert_eq!(step_depths(&list(&["loop_end", "key"])), vec![0, 0]);
    }

    #[test]
    fn finds_loop_pairs() {
        let steps = list(&["loop_start", "loop_start", "key", "loop_end", "key", "loop_end", "loop_end"]);
        assert_eq!(matching_loop(&steps, 0), Some(5));
        assert_eq!(matching_loop(&steps, 5), Some(0));
        assert_eq!(matching_loop(&steps, 1), Some(3));
        assert_eq!(matching_loop(&steps, 3), Some(1));
        assert_eq!(matching_loop(&steps, 2), None);
        assert_eq!(matching_loop(&steps, 6), None);
        assert_eq!(matching_loop(&steps, 9), None);
    }

    #[test]
    fn inserts_up_to_limit() {
        let mut steps = list(&["key", "wait"]);
        assert_eq!(insert_steps(&mut steps, 1, list(&["text"])), 1);
        assert_eq!(kinds(&steps), ["key", "text", "wait"]);
        assert_eq!(insert_steps(&mut steps, 99, list(&["click"])), 1);
        assert_eq!(kinds(&steps)[3], "click");
        let mut full = vec![default_step("key"); MAX_STEPS - 1];
        assert_eq!(insert_steps(&mut full, 0, list(&["wait", "wait", "wait"])), 1);
        assert_eq!(full.len(), MAX_STEPS);
        assert_eq!(step_kind(&full[0]), "wait");
    }

    #[test]
    fn duplicates_whole_loops() {
        let mut steps = list(&["key", "loop_start", "wait", "loop_end", "text"]);
        assert_eq!(duplicate_step(&mut steps, 0), Some(1));
        assert_eq!(kinds(&steps), ["key", "key", "loop_start", "wait", "loop_end", "text"]);
        // 「ここまで」を選んでも、組ごと複製して組の下に入れる
        assert_eq!(duplicate_step(&mut steps, 4), Some(5));
        assert_eq!(
            kinds(&steps),
            ["key", "key", "loop_start", "wait", "loop_end", "loop_start", "wait", "loop_end", "text"]
        );
        assert_eq!(duplicate_step(&mut steps, 99), None);
        let mut full = vec![default_step("key"); MAX_STEPS];
        assert_eq!(duplicate_step(&mut full, 0), None);
        assert_eq!(full.len(), MAX_STEPS);
    }

    #[test]
    fn deletes_loop_markers_in_pairs() {
        let mut steps = list(&["key", "loop_start", "wait", "loop_end", "text"]);
        assert_eq!(delete_step(&mut steps, 3), Some(2));
        assert_eq!(kinds(&steps), ["key", "wait", "text"]);
        assert_eq!(delete_step(&mut steps, 2), Some(1));
        assert_eq!(delete_step(&mut steps, 0), Some(0));
        assert_eq!(delete_step(&mut steps, 0), None);
        assert!(steps.is_empty());
        let mut steps = list(&["loop_start", "wait", "loop_end"]);
        assert_eq!(delete_step(&mut steps, 0), Some(0));
        assert_eq!(kinds(&steps), ["wait"]);
        // 組の無い印は、それだけ消す
        let mut steps = list(&["key", "loop_end"]);
        assert_eq!(delete_step(&mut steps, 1), Some(0));
        assert_eq!(kinds(&steps), ["key"]);
    }

    #[test]
    fn moves_without_breaking_loops() {
        let mut steps = list(&["key", "loop_start", "wait", "loop_end"]);
        assert_eq!(move_step(&mut steps, 0, true), None);
        assert_eq!(move_step(&mut steps, 3, false), None);
        // 「ここから」を上へ動かすと、くり返しの範囲が広がる
        assert_eq!(move_step(&mut steps, 1, true), Some(0));
        assert_eq!(kinds(&steps), ["loop_start", "key", "wait", "loop_end"]);
        // 「ここまで」を「ここから」より上へは動かせない
        let mut steps = list(&["loop_start", "loop_end", "key"]);
        assert_eq!(move_step(&mut steps, 1, true), None);
        assert_eq!(move_step(&mut steps, 0, false), None);
        assert_eq!(kinds(&steps), ["loop_start", "loop_end", "key"]);
        // もともと組が崩れていれば、動かせる
        let mut steps = list(&["loop_end", "key"]);
        assert_eq!(move_step(&mut steps, 0, false), Some(1));
    }

    #[test]
    fn parses_numbers() {
        assert_eq!(parse_ms("", 100), Some(0));
        assert_eq!(parse_ms(" 50 ", 100), Some(50));
        assert_eq!(parse_ms("１００", 100), Some(100));
        assert_eq!(parse_ms("101", 100), None);
        assert_eq!(parse_ms("-1", 100), None);
        assert_eq!(parse_seconds("1"), Some(1000));
        assert_eq!(parse_seconds("0.5"), Some(500));
        assert_eq!(parse_seconds(".25"), Some(250));
        assert_eq!(parse_seconds("1.25"), Some(1250));
        assert_eq!(parse_seconds("２．５"), Some(2500));
        assert_eq!(parse_seconds("3."), Some(3000));
        assert_eq!(parse_seconds("0.0005"), None);
        assert_eq!(parse_seconds(""), None);
        assert_eq!(parse_seconds("."), None);
        assert_eq!(parse_seconds("-1"), None);
        assert_eq!(parse_seconds("1,5"), None);
        assert_eq!(parse_int("-3"), Some(-3));
        assert_eq!(parse_int("－１２"), Some(-12));
        assert_eq!(parse_int("+4"), Some(4));
        assert_eq!(parse_int(""), None);
        assert_eq!(parse_int("1.5"), None);
    }

    #[test]
    fn finds_error_step() {
        assert_eq!(error_step_index("手順 3: 待つ時間は..."), Some(2));
        assert_eq!(error_step_index("手順 12: x"), Some(11));
        assert_eq!(error_step_index("手順を 1 つ以上入れてください"), None);
        assert_eq!(error_step_index("手順 0: x"), None);
        // compile_steps の誤りと合わせる
        let steps = list(&["key", "text"]);
        let e = compile_steps(&steps).unwrap_err();
        assert_eq!(error_step_index(&e), Some(1));
    }

    #[test]
    fn summaries() {
        let steps = list(&["loop_start", "wait", "loop_end", "key", "text"]);
        // 読めない手順（空の文字）は待ち時間に数えない。くり返しの回数は掛ける
        assert_eq!(editor_summary(&steps), "手順 5 / 200・待ち時間の合計 1 秒（上限 60 秒）");
        assert_eq!(steps_summary(&steps), "5 手順（合計の待ち時間 1 秒）");
        assert!(steps_summary(&[]).starts_with("手順がありません"));
    }

    #[test]
    fn changes_kind_except_loops() {
        let mut steps = list(&["key", "loop_start", "loop_end"]);
        assert!(change_kind(&mut steps, 0, "wait"));
        assert_eq!(steps[0], default_step("wait"));
        assert!(!change_kind(&mut steps, 0, "wait"));
        assert!(!change_kind(&mut steps, 0, "loop_end"));
        assert!(!change_kind(&mut steps, 1, "key"));
        assert!(!change_kind(&mut steps, 9, "key"));
        assert_eq!(kinds(&steps), ["wait", "loop_start", "loop_end"]);
    }

    #[test]
    fn undo_restores_steps_in_order() {
        let mut history = History::default();
        assert!(!history.can_undo());
        let first = list(&["key", "loop_start", "wait", "loop_end"]);
        let mut steps = first.clone();
        // くり返しの組を消す
        delete_step(&mut steps, 1);
        history.record(first.clone(), Some(1));
        // 同じ手順を続けて書き換えた分は、1 回で戻る
        let second = steps.clone();
        for ms in [1, 12, 123] {
            history.before_edit(&steps, 1);
            steps[1].ms = ms;
        }
        // 選び直したあとの書き換えは、別に戻る
        history.end_edit();
        let third = steps.clone();
        history.before_edit(&steps, 1);
        steps[1].ms = 4;
        assert_eq!(history.undo(), Some((third, Some(1))));
        assert_eq!(history.undo(), Some((second, Some(1))));
        assert_eq!(history.undo(), Some((first, Some(1))));
        assert_eq!(history.undo(), None);
        for _ in 0..MAX_UNDO + 5 {
            history.record(Vec::new(), None);
        }
        assert_eq!(history.entries.len(), MAX_UNDO);
    }

    #[test]
    fn recording_notice_counts_down() {
        assert_eq!(recording_notice(0, 120_000), "記録中。Pause で終了（残り 120 秒）");
        assert!(recording_notice(119_500, 120_000).contains("残り 1 秒"));
        assert!(recording_notice(130_000, 120_000).contains("残り 0 秒"));
    }

    #[test]
    fn test_watch_follows_run() {
        let mut watch = TestWatch::default();
        assert_eq!(watch.tick(false, 200), TestState::Waiting);
        assert_eq!(watch.tick(true, 200), TestState::Waiting);
        assert_eq!(watch.tick(true, 200), TestState::Waiting);
        assert_eq!(watch.tick(true, 200), TestState::Running);
        assert_eq!(watch.tick(false, 200), TestState::Finished);
        let mut watch = TestWatch::default();
        let states: Vec<_> = (0..50).map(|_| watch.tick(false, 200)).collect();
        assert_eq!(states[48], TestState::Waiting);
        assert_eq!(states[49], TestState::NotStarted);
    }

    #[test]
    fn snippet_choices_keep_missing_names() {
        let names: Vec<String> = ["[社内] 挨拶", "住所", "住所"].iter().map(|s| s.to_string()).collect();
        let (choices, index) = snippet_choices(&names, "", None);
        assert_eq!((choices.len(), index), (2, None));
        // グループを省いた名前は、そのまま残す
        let (choices, index) = snippet_choices(&names, "挨拶", Some("[社内] 挨拶"));
        assert_eq!(index, Some(0));
        assert_eq!(choices[0], ("[社内] 挨拶".to_string(), "挨拶".to_string()));
        let (choices, index) = snippet_choices(&names, "消した", None);
        assert_eq!(index, Some(2));
        assert_eq!(choices[2], ("消した（見つかりません）".to_string(), "消した".to_string()));
    }
}
