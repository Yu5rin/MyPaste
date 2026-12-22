//! キー割り当ての判断ロジック。
//!
//! 「このきっかけ（[`Trigger`]）で、この動作をする」という割り当て（[`Rule`]）を、
//! `settings.json` の書き方（[`HotkeyRuleSetting`]）から読み取り、検証する。
//! きっかけは、キーの組み合わせのほか、修飾キーだけ・マウスのボタンやホイール・
//! 修飾キーの 2 回押し・文字の入力（決まった文字を打ったとき）を選べる。
//! 実際にキーを送ったりプログラムを開いたりするのは [`crate::actions`]、
//! キーを捕まえるのは [`crate::keyboard`]、編集する画面は [`crate::hotkey_window`]。
//! マクロの手順は [`crate::macros`]。
//!
//! Win32 API に触れないので、Linux 上でもテストを実行して確かめられる。

use crate::clip_history::Modifier;
use crate::config::HotkeyRuleSetting;
use crate::macros::{self, Step};
use crate::remap_logic::{self, Hotkey};
use crate::text_transform::{self, Transform};

/// 1 つの割り当てで送れるキー操作の数の上限（誤って長大な列を書いた場合に備える）。
const MAX_KEY_SEQUENCE: usize = 32;
/// 1 つの割り当てで入力できる文字数の上限。
const MAX_TEXT_CHARS: usize = 4000;
/// 割り当ての名前の文字数の上限。
pub const MAX_NAME_CHARS: usize = 40;
/// 文字の入力をきっかけにするときの、文字数の下限と上限。
pub const MIN_TYPED_CHARS: usize = 2;
pub const MAX_TYPED_CHARS: usize = 32;

// --- きっかけ ---

/// 修飾キーの左右。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Side {
    /// 左右どちらでもよい。
    #[default]
    Any,
    Left,
    Right,
}

impl Side {
    /// 2 つの指定が、同じ押し方で両方とも当てはまることがあるか（どちらでもよいは左右の両方と重なる）。
    pub fn overlaps(self, other: Side) -> bool {
        self == Side::Any || other == Side::Any || self == other
    }

    /// 名前の前に付ける印（`L` / `R`）。
    fn prefix(self) -> &'static str {
        match self {
            Side::Any => "",
            Side::Left => "L",
            Side::Right => "R",
        }
    }
}

/// きっかけの修飾キーそれぞれの左右。組み合わせに含まない修飾キーは [`Side::Any`] にしておく。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModSides {
    pub ctrl: Side,
    pub shift: Side,
    pub alt: Side,
    pub win: Side,
}

impl ModSides {
    /// すべて左右どちらでもよい。
    pub const ANY: ModSides = ModSides {
        ctrl: Side::Any,
        shift: Side::Any,
        alt: Side::Any,
        win: Side::Any,
    };

    fn overlaps(&self, other: &ModSides) -> bool {
        self.ctrl.overlaps(other.ctrl)
            && self.shift.overlaps(other.shift)
            && self.alt.overlaps(other.alt)
            && self.win.overlaps(other.win)
    }

    /// 組み合わせ `flags` に含む修飾キーの左右だけを残す（含まない修飾キーは左右どちらでもよい）。
    /// 画面で修飾キーのチェックを外したときに、その左右の指定を残さないために使う。
    pub fn restricted_to(&self, flags: &Hotkey) -> ModSides {
        let keep = |on: bool, side: Side| if on { side } else { Side::Any };
        ModSides {
            ctrl: keep(flags.ctrl, self.ctrl),
            shift: keep(flags.shift, self.shift),
            alt: keep(flags.alt, self.alt),
            win: keep(flags.win, self.win),
        }
    }

    /// 組み合わせに含まない修飾キーに、左右を指定していないか。
    fn fits(&self, flags: &Hotkey) -> bool {
        (flags.ctrl || self.ctrl == Side::Any)
            && (flags.shift || self.shift == Side::Any)
            && (flags.alt || self.alt == Side::Any)
            && (flags.win || self.win == Side::Any)
    }
}

/// きっかけに使えるマウスの操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButtonTrigger {
    /// 中央のボタン（ホイールを押す）。
    Middle,
    /// 横のボタン（ふつうは「戻る」）。
    X1,
    /// 横のボタン（ふつうは「進む」）。
    X2,
    /// ホイールを上（奥）へ回す。
    WheelUp,
    /// ホイールを下（手前）へ回す。
    WheelDown,
}

impl MouseButtonTrigger {
    pub const ALL: [MouseButtonTrigger; 5] = [
        MouseButtonTrigger::Middle,
        MouseButtonTrigger::X1,
        MouseButtonTrigger::X2,
        MouseButtonTrigger::WheelUp,
        MouseButtonTrigger::WheelDown,
    ];

    /// きっかけの書き方での名前。
    pub fn name(self) -> &'static str {
        match self {
            MouseButtonTrigger::Middle => "MouseMiddle",
            MouseButtonTrigger::X1 => "MouseX1",
            MouseButtonTrigger::X2 => "MouseX2",
            MouseButtonTrigger::WheelUp => "WheelUp",
            MouseButtonTrigger::WheelDown => "WheelDown",
        }
    }

    /// 名前から読む（大文字小文字は区別しない）。
    pub fn from_name(name: &str) -> Option<MouseButtonTrigger> {
        let name = name.trim();
        MouseButtonTrigger::ALL
            .into_iter()
            .find(|b| b.name().eq_ignore_ascii_case(name))
    }

    /// ホイールか。
    pub fn is_wheel(self) -> bool {
        matches!(self, MouseButtonTrigger::WheelUp | MouseButtonTrigger::WheelDown)
    }
}

/// 2 回押しに使う修飾キー（クリップボードの履歴の 2 回押しと同じもの）。
pub type DoubleKey = Modifier;

/// 2 回押しの書き方（名前, 修飾キー）。
const DOUBLE_KEYS: [(&str, DoubleKey); 3] = [
    ("DoubleCtrl", Modifier::Ctrl),
    ("DoubleShift", Modifier::Shift),
    ("DoubleAlt", Modifier::Alt),
];

/// 修飾キーの書き方（名前, どの修飾キーか（0 Ctrl・1 Shift・2 Alt・3 Win）, 左右）。
const MODIFIER_PARTS: &[(&str, usize, Side)] = &[
    ("ctrl", 0, Side::Any),
    ("control", 0, Side::Any),
    ("lctrl", 0, Side::Left),
    ("lcontrol", 0, Side::Left),
    ("rctrl", 0, Side::Right),
    ("rcontrol", 0, Side::Right),
    ("shift", 1, Side::Any),
    ("lshift", 1, Side::Left),
    ("rshift", 1, Side::Right),
    ("alt", 2, Side::Any),
    ("lalt", 2, Side::Left),
    ("ralt", 2, Side::Right),
    ("win", 3, Side::Any),
    ("windows", 3, Side::Any),
    ("lwin", 3, Side::Left),
    ("rwin", 3, Side::Right),
];

/// 割り当てのきっかけ（解析済みのもの）。
///
/// `settings.json` には [`Trigger::format`] の形の文字列で保存する（`hotkey` の欄）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    /// 修飾キーとキーの組み合わせを押したとき（例 `Ctrl+Alt+V`、`RCtrl+Space`、`NonConvert`）。
    /// `sides` は修飾キーそれぞれの左右。
    Key { hotkey: Hotkey, sides: ModSides },
    /// 修飾キーだけを押して、ほかのキーを押さずに離したとき（例 `RCtrl`）。
    /// `vk` は左右を分けた仮想キーコード（`0xA2` 左 Ctrl など）か、左右どちらでもよい
    /// `0x11`（Ctrl）・`0x10`（Shift）・`0x12`（Alt）。Win は `0x5B`（左）か `0x5C`（右）。
    /// 「キーを別のキーに置き換える」では、その修飾キーそのものを置き換える。
    ModifierAlone { vk: u32 },
    /// マウスのボタンやホイール（例 `Ctrl+WheelUp`、`MouseX1`）。`hotkey` は修飾キーの印だけ
    /// （`vk` は 0）。
    Mouse {
        button: MouseButtonTrigger,
        hotkey: Hotkey,
        sides: ModSides,
    },
    /// 修飾キーを素早く 2 回押したとき（例 `DoubleShift`）。
    Double(DoubleKey),
    /// 決まった文字を打ったとき（例 `Typed:btw`）。`on_terminator` が真なら、その文字に続けて
    /// Space・Enter・Tab を押したときにする（`TypedEnd:btw`）。大文字小文字は区別する。
    Typed { text: String, on_terminator: bool },
}

/// 大文字小文字を区別せずに、先頭の決まった文字を取り除く。
fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

/// 修飾キーを `Ctrl+`・`RShift+` のように並べる（Ctrl・Shift・Alt・Win の順）。
fn format_modifiers(flags: &Hotkey, sides: &ModSides) -> String {
    let mut text = String::new();
    for (on, side, name) in [
        (flags.ctrl, sides.ctrl, "Ctrl"),
        (flags.shift, sides.shift, "Shift"),
        (flags.alt, sides.alt, "Alt"),
        (flags.win, sides.win, "Win"),
    ] {
        if on {
            text.push_str(side.prefix());
            text.push_str(name);
            text.push('+');
        }
    }
    text
}

/// 修飾キーだけのきっかけに使える仮想キーコードか。
fn is_modifier_alone_vk(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

impl Trigger {
    /// きっかけの書き方を解析する。大文字小文字と（文字の入力以外の）空白は区別しない。
    ///
    /// ```text
    /// キー           : [修飾キー "+"]* キー名       例 "Ctrl+Alt+V", "RCtrl+Space", "NonConvert"
    /// 修飾キーだけ   : 修飾キー名 1 つ               例 "RCtrl", "LShift", "Ctrl"
    /// マウス         : [修飾キー "+"]* マウス名      例 "Ctrl+WheelUp", "MouseX1"
    ///                  マウス名 = MouseMiddle | MouseX1 | MouseX2 | WheelUp | WheelDown
    /// 2 回押し       : DoubleCtrl | DoubleShift | DoubleAlt
    /// 文字の入力     : "Typed:" 文字  |  "TypedEnd:" 文字（続けて Space・Enter・Tab）
    /// 修飾キー       : Ctrl | Shift | Alt | Win（左右どちらでも）| LCtrl | RCtrl | LShift |
    ///                  RShift | LAlt | RAlt | LWin | RWin（その側だけ）
    /// ```
    ///
    /// 解析できても、使ってよいかどうかは [`Trigger::validate`] で別に確かめる。
    pub fn parse(text: &str) -> Result<Trigger, String> {
        let trimmed = text.trim();
        if let Some(rest) = strip_prefix_ignore_case(trimmed, "typedend:") {
            return Ok(Trigger::Typed {
                text: rest.trim().to_string(),
                on_terminator: true,
            });
        }
        if let Some(rest) = strip_prefix_ignore_case(trimmed, "typed:") {
            return Ok(Trigger::Typed {
                text: rest.trim().to_string(),
                on_terminator: false,
            });
        }
        if trimmed.is_empty() {
            return Err("きっかけ（キー）が指定されていません".into());
        }
        if let Some((_, key)) = DOUBLE_KEYS.iter().find(|(n, _)| n.eq_ignore_ascii_case(trimmed)) {
            return Ok(Trigger::Double(*key));
        }
        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        let Some((last, modifiers)) = parts.split_last() else {
            return Err("きっかけ（キー）が指定されていません".into());
        };
        let mut hotkey = Hotkey::NONE;
        let mut sides = ModSides::ANY;
        for m in modifiers {
            if m.is_empty() {
                return Err(format!("「{trimmed}」の書き方が正しくありません"));
            }
            let lower = m.to_ascii_lowercase();
            let Some(&(_, which, side)) = MODIFIER_PARTS.iter().find(|(n, _, _)| *n == lower) else {
                return Err(format!("修飾キー「{lower}」には対応していません"));
            };
            let (flag, current) = match which {
                0 => (&mut hotkey.ctrl, &mut sides.ctrl),
                1 => (&mut hotkey.shift, &mut sides.shift),
                2 => (&mut hotkey.alt, &mut sides.alt),
                _ => (&mut hotkey.win, &mut sides.win),
            };
            if *flag && *current != side {
                return Err(format!("「{trimmed}」では、同じ修飾キーの左右を食い違って書いています"));
            }
            *flag = true;
            *current = side;
        }
        let last_lower = last.to_ascii_lowercase();
        if MODIFIER_PARTS.iter().any(|(n, _, _)| *n == last_lower) {
            if !modifiers.is_empty() {
                return Err(format!(
                    "「{last}」は修飾キーです。修飾キーだけをきっかけにするときは、1 つだけ書きます（例: RCtrl）"
                ));
            }
            if matches!(last_lower.as_str(), "win" | "windows") {
                return Err("Win だけをきっかけにするときは、LWin か RWin と書いてください".into());
            }
            let vk = remap_logic::find_modifier(last).unwrap_or(0);
            return Ok(Trigger::ModifierAlone { vk });
        }
        if let Some(button) = MouseButtonTrigger::from_name(last) {
            return Ok(Trigger::Mouse {
                button,
                hotkey,
                sides,
            });
        }
        if DOUBLE_KEYS.iter().any(|(n, _)| n.eq_ignore_ascii_case(last)) {
            return Err(format!("「{last}」は修飾キーと組み合わせられません"));
        }
        if last.is_empty() {
            return Err(format!("「{trimmed}」の書き方が正しくありません"));
        }
        hotkey.vk = remap_logic::find_key(last).ok_or_else(|| remap_logic::unknown_key_message(last))?;
        Ok(Trigger::Key { hotkey, sides })
    }

    /// 決まった形の文字列にする（[`Trigger::parse`] で読み戻せる）。
    pub fn format(&self) -> String {
        match self {
            Trigger::Key { hotkey, sides } => format!(
                "{}{}",
                format_modifiers(hotkey, sides),
                remap_logic::key_name(hotkey.vk).unwrap_or("?")
            ),
            Trigger::ModifierAlone { vk } => remap_logic::modifier_name(*vk).unwrap_or("?").to_string(),
            Trigger::Mouse {
                button,
                hotkey,
                sides,
            } => format!("{}{}", format_modifiers(hotkey, sides), button.name()),
            Trigger::Double(key) => DOUBLE_KEYS
                .iter()
                .find(|(_, k)| k == key)
                .map_or("?", |(n, _)| n)
                .to_string(),
            Trigger::Typed {
                text,
                on_terminator: false,
            } => format!("Typed:{text}"),
            Trigger::Typed {
                text,
                on_terminator: true,
            } => format!("TypedEnd:{text}"),
        }
    }

    /// 一覧に出す短い説明（例 `Ctrl+Alt+V`、`RCtrl（単独）`、`Shift を 2 回`、`「btw」と入力`）。
    pub fn describe(&self) -> String {
        match self {
            Trigger::Key { .. } | Trigger::Mouse { .. } => self.format(),
            Trigger::ModifierAlone { .. } => format!("{}（単独）", self.format()),
            Trigger::Double(key) => format!(
                "{} を 2 回",
                match key {
                    Modifier::Ctrl => "Ctrl",
                    Modifier::Shift => "Shift",
                    Modifier::Alt => "Alt",
                }
            ),
            Trigger::Typed {
                text,
                on_terminator: false,
            } => format!("「{text}」と入力"),
            Trigger::Typed {
                text,
                on_terminator: true,
            } => format!("「{text}」と入力して区切る"),
        }
    }

    /// きっかけの種類の名前（説明の文に使う）。
    pub fn kind_name(&self) -> &'static str {
        match self {
            Trigger::Key { .. } => "キー",
            Trigger::ModifierAlone { .. } => "修飾キーだけ",
            Trigger::Mouse { .. } => "マウス",
            Trigger::Double(_) => "2 回押し",
            Trigger::Typed { .. } => "文字の入力",
        }
    }

    /// きっかけとして使ってよいかを確かめる。
    ///
    /// - キー: [`Hotkey::validate_trigger`] と同じ（文字や Enter などは Ctrl・Alt・Win との
    ///   組み合わせが必要。F1〜F24 や無変換などは単独でよい）。
    /// - マウス: 中央・横のボタンは単独でよい。ホイールは修飾キーとの組み合わせが必要。
    /// - 文字の入力: 2〜32 文字。改行などの制御文字や、前後の空白は使えない。
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Trigger::Key { hotkey, sides } => {
                if !sides.fits(hotkey) {
                    return Err("修飾キーの左右の指定が正しくありません".into());
                }
                hotkey.validate_trigger()
            }
            Trigger::ModifierAlone { vk } => {
                if is_modifier_alone_vk(*vk) {
                    Ok(())
                } else {
                    Err("修飾キーが正しくありません".into())
                }
            }
            Trigger::Mouse {
                button,
                hotkey,
                sides,
            } => {
                if hotkey.vk != 0 || !sides.fits(hotkey) {
                    return Err("マウスのきっかけの書き方が正しくありません".into());
                }
                if button.is_wheel() && !hotkey.has_modifiers() {
                    return Err(
                        "ホイールには Ctrl・Shift・Alt・Win のどれかを組み合わせてください（単独では、普段のスクロールができなくなります）"
                            .into(),
                    );
                }
                Ok(())
            }
            Trigger::Double(_) => Ok(()),
            Trigger::Typed { text, .. } => {
                let count = text.chars().count();
                if !(MIN_TYPED_CHARS..=MAX_TYPED_CHARS).contains(&count) {
                    return Err(format!(
                        "きっかけにする文字は {MIN_TYPED_CHARS}〜{MAX_TYPED_CHARS} 文字にしてください"
                    ));
                }
                if text.chars().any(char::is_control) {
                    return Err("きっかけにする文字には、改行やタブは使えません".into());
                }
                if text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace) {
                    return Err("きっかけにする文字の前後には、空白を入れられません".into());
                }
                Ok(())
            }
        }
    }

    /// 2 つのきっかけが、同じ操作で両方とも当てはまることがあるか。
    ///
    /// - キー・マウス: 同じキー（ボタン）と同じ修飾キーで、左右の指定が重なる
    ///   （左右どちらでもよいは、左だけ・右だけの両方と重なる）。
    /// - 修飾キーだけ: 同じ修飾キーで、左右の指定が重なる。
    /// - 2 回押し: 同じ修飾キー。修飾キーだけ（左右どちらでも）とも重なる（1 回目で当てはまる）。
    /// - 文字の入力: 片方の文字が、もう片方の文字の終わりと同じ（同じ文字を含む）。片方がすぐに
    ///   入れる（`Typed:`）なら、もう片方の途中に含まれるだけでも重なる（打っている途中で先に当て
    ///   はまり、打った文字の覚えを消すので、もう片方は使われない。例 `Typed:ab` と `Typed:abc`）。
    pub fn conflicts_with(&self, other: &Trigger) -> bool {
        match (self, other) {
            (
                Trigger::Key {
                    hotkey: a,
                    sides: sa,
                },
                Trigger::Key {
                    hotkey: b,
                    sides: sb,
                },
            ) => a == b && sa.overlaps(sb),
            (
                Trigger::Mouse {
                    button: ba,
                    hotkey: a,
                    sides: sa,
                },
                Trigger::Mouse {
                    button: bb,
                    hotkey: b,
                    sides: sb,
                },
            ) => ba == bb && a == b && sa.overlaps(sb),
            (Trigger::ModifierAlone { vk: a }, Trigger::ModifierAlone { vk: b }) => {
                modifier_vks_overlap(*a, *b)
            }
            (Trigger::Double(a), Trigger::Double(b)) => a == b,
            (Trigger::Double(key), Trigger::ModifierAlone { vk })
            | (Trigger::ModifierAlone { vk }, Trigger::Double(key)) => key.matches(*vk),
            (
                Trigger::Typed {
                    text: a,
                    on_terminator: end_a,
                },
                Trigger::Typed {
                    text: b,
                    on_terminator: end_b,
                },
            ) => {
                !a.is_empty()
                    && !b.is_empty()
                    && (a.ends_with(b.as_str())
                        || b.ends_with(a.as_str())
                        || (!end_a && b.contains(a.as_str()))
                        || (!end_b && a.contains(b.as_str())))
            }
            _ => false,
        }
    }
}

/// 修飾キーの仮想キーコードを（どの修飾キーか, 左右）にする。
fn modifier_vk_side(vk: u32) -> Option<(usize, Side)> {
    Some(match vk {
        0x11 => (0, Side::Any),
        0xA2 => (0, Side::Left),
        0xA3 => (0, Side::Right),
        0x10 => (1, Side::Any),
        0xA0 => (1, Side::Left),
        0xA1 => (1, Side::Right),
        0x12 => (2, Side::Any),
        0xA4 => (2, Side::Left),
        0xA5 => (2, Side::Right),
        0x5B => (3, Side::Left),
        0x5C => (3, Side::Right),
        _ => return None,
    })
}

/// 2 つの修飾キーの仮想キーコードが、同じキーを指すことがあるか。
fn modifier_vks_overlap(a: u32, b: u32) -> bool {
    match (modifier_vk_side(a), modifier_vk_side(b)) {
        (Some((ka, sa)), Some((kb, sb))) => ka == kb && sa.overlaps(sb),
        _ => a == b,
    }
}

// --- 動作 ---

/// 動作の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    SendKeys,
    TypeText,
    Run,
    PastePlain,
    PasteTransform,
    PasteSnippet,
    ClipboardHistory,
    ToggleTopmost,
    ShowList,
    Macro,
    RemapKey,
    Block,
}

/// 動作の種類ごとの説明（設定値の名前、画面に出す名前、内容欄の見出し、補足）。
pub struct ActionInfo {
    pub kind: ActionKind,
    /// settings.json に書く名前。
    pub key: &'static str,
    /// 画面に出す名前。
    pub name: &'static str,
    /// 内容の欄の見出し。内容が要らない動作では `None`。
    pub value_label: Option<&'static str>,
    /// 補足の説明。
    pub hint: &'static str,
    /// 引数の欄を使うか。
    pub uses_args: bool,
    /// 内容を、文字の欄ではなく「整え方」のチェックで選ぶか（文字を整えて貼り付け）。
    pub uses_transforms: bool,
    /// 内容を、文字の欄ではなく手順の一覧（`steps`）で決めるか（マクロ）。
    // 手順の一覧を出し分けるのに、割り当ての画面（画面の担当）が使う。
    #[allow(dead_code)]
    pub uses_steps: bool,
}

/// 動作の一覧（設定画面の一覧もこの順に並べる）。
pub const ACTIONS: [ActionInfo; 12] = [
    ActionInfo {
        kind: ActionKind::SendKeys,
        key: "send_keys",
        name: "キーを送る",
        value_label: Some("送るキー（例: Ctrl+Alt+V, V, Enter）"),
        hint: "カンマで区切ると、左から順に送ります。A〜Z、0〜9、F1〜F24、Enter・Tab・Esc などの操作キー、矢印キー、NonConvert（無変換）、Convert（変換）、Numpad0〜9、VolumeUp、修飾キーだけ（Ctrl など）も使えます。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::TypeText,
        key: "type_text",
        name: "文字を入力する",
        value_label: Some("入力する文字（改行もそのまま入力します）"),
        hint: "{date} は今日の日付（2026/10/05）、{time} は今の時刻（13:45）、{datetime} は両方に置き換えます。{ そのものは {{、} は }} と書きます。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::Macro,
        key: "macro",
        name: "マクロ（手順を順番に実行）",
        value_label: None,
        hint: "キーを押す・文字を入れる・クリックする・マウスを動かす・待つ・くり返すなどの手順を、上から順に実行します。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: true,
    },
    ActionInfo {
        kind: ActionKind::Run,
        key: "run",
        name: "プログラムやファイル・URL を開く",
        value_label: Some("開くもの（例: notepad.exe、C:\\資料\\一覧.xlsx、https://...）"),
        hint: "エクスプローラーでダブルクリックしたときと同じように開きます。プログラムに渡す引数があれば、下の「引数」に書きます。",
        uses_args: true,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::PastePlain,
        key: "paste_plain",
        name: "書式なしで貼り付け",
        value_label: None,
        hint: "クリップボードの文字だけを貼り付けます（文字の色や太字、表の書式などは付きません）。貼り付けたあとのクリップボードも文字だけになります。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::PasteTransform,
        key: "paste_transform",
        name: "文字を整えて貼り付け",
        value_label: Some("整え方（チェックしたものを、左の列の上から順に当てます）"),
        hint: "",
        uses_args: false,
        uses_transforms: true,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::PasteSnippet,
        key: "paste_snippet",
        name: "定型文を貼り付け",
        value_label: Some("定型文の名前（定型文の画面の一覧に出ている名前）"),
        hint: "登録した定型文を、一覧を出さずにすぐ貼り付けます。{date} などは貼り付けるときに置き換えます。名前が見つからないときは、画面に「定型文が見つかりません」と出ます。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::ClipboardHistory,
        key: "clipboard_history",
        name: "クリップボードの履歴から貼り付け",
        value_label: None,
        hint: "最近コピーした文字の一覧を出し、選んだものを書式なしで貼り付けます（クリックか、矢印キーと Enter で選びます）。設定画面の「履歴の一覧」でも、一覧を出すキーや件数を決められます。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::RemapKey,
        key: "remap_key",
        name: "キーを別のキーに置き換える",
        value_label: Some("置き換え先のキー（例: Ctrl、Esc、Enter）"),
        hint: "押したキーを、別のキーとして扱います（押すのも離すのも置き換えるので、押したままにもできます）。きっかけは、修飾キーを組み合わせない 1 つのキー（例: CapsLock、NonConvert）か、修飾キーだけ（例: RAlt）にします。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::Block,
        key: "block",
        name: "何もしない（キーを無効にする）",
        value_label: None,
        hint: "押しても何も起きないようにします（うっかり押しやすいキーを止めるときに使います）。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::ToggleTopmost,
        key: "toggle_topmost",
        name: "前面のウィンドウを常に手前に表示（切り替え）",
        value_label: None,
        hint: "押すたびに、いま使っているウィンドウを常に手前に表示する・やめるを切り替えます。管理者として実行しているアプリのウィンドウには効きません。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
    ActionInfo {
        kind: ActionKind::ShowList,
        key: "show_list",
        name: "キー割り当ての一覧を表示",
        value_label: None,
        hint: "いま使える値貼り付けのキーとキー割り当てを、一覧で表示します（トレイメニューの「キー割り当ての一覧」と同じ）。",
        uses_args: false,
        uses_transforms: false,
        uses_steps: false,
    },
];

impl ActionKind {
    pub fn info(self) -> &'static ActionInfo {
        ACTIONS
            .iter()
            .find(|a| a.kind == self)
            .unwrap_or(&ACTIONS[0])
    }

    /// settings.json の値から読む。知らない値は `None`。
    pub fn from_setting(text: &str) -> Option<ActionKind> {
        ACTIONS
            .iter()
            .find(|a| a.key.eq_ignore_ascii_case(text.trim()))
            .map(|a| a.kind)
    }
}

/// 実行する動作（内容を解析済みのもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    SendKeys(Vec<Hotkey>),
    /// 文字を入力する。`paste` が真なら、クリップボードを使って一度に貼り付ける
    /// （偽なら 1 文字ずつキー入力として送る）。
    TypeText { text: String, paste: bool },
    Run { target: String, args: String },
    PastePlain,
    /// クリップボードの文字を整えて貼り付ける（クリップボードの中身は変えない）。
    PasteTransform(Vec<Transform>),
    /// 名前で選んだ定型文を貼り付ける。
    PasteSnippet(String),
    ClipboardHistory,
    ToggleTopmost,
    ShowList,
    /// マクロ（手順を順番に実行する。くり返しは展開していない。[`crate::macros`]）。
    Macro(Vec<Step>),
    /// きっかけのキーを、押すのも離すのも `to` に置き換える。`to` は修飾キーそのもの
    /// （`vk` が `0x11` など）のこともある。
    RemapKey { to: Hotkey },
    Block,
}

/// 実際に使う割り当て（検証済み・有効なものだけ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// 割り当ての名前（空のこともある）。
    // 実行中の記録や通知に名前を出すのは、別の作業（実行の担当）で使う。
    #[allow(dead_code)]
    pub name: String,
    pub trigger: Trigger,
    /// 対象アプリ（大文字のプロセス名）。空ならすべてのアプリ。
    pub apps: Vec<String>,
    /// 除くアプリ（大文字のプロセス名）。ここにあるアプリでは効かない。
    pub exclude_apps: Vec<String>,
    pub action: Action,
}

/// 誤りのある欄。設定画面で、直すべき欄へ移るために使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// きっかけ（settings.json の `hotkey`）。
    Hotkey,
    Action,
    Value,
    /// マクロの手順。
    Steps,
    /// 割り当ての名前。
    Name,
}

/// 割り当ての誤り。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleError {
    pub field: Field,
    pub message: String,
}

fn error(field: Field, message: impl Into<String>) -> RuleError {
    RuleError {
        field,
        message: message.into(),
    }
}

impl Rule {
    /// settings.json の書き方から読み、検証する（`enabled` は見ない）。
    ///
    /// 確かめること: きっかけの書き方と使ってよいか（[`Trigger::validate`]）、動作の内容、
    /// きっかけと動作の組み合わせ（「キーを別のキーに置き換える」は 1 つのキーか修飾キーだけ、
    /// 文字の入力をきっかけにするときは「何もしない」を使えない）、マクロの手順、名前の長さ。
    pub fn from_setting(setting: &HotkeyRuleSetting) -> Result<Rule, RuleError> {
        let trigger = Trigger::parse(&setting.hotkey).map_err(|e| error(Field::Hotkey, e))?;
        let kind = ActionKind::from_setting(&setting.action);
        if kind == Some(ActionKind::RemapKey) {
            validate_remap_trigger(&trigger).map_err(|e| error(Field::Hotkey, e))?;
        } else {
            trigger.validate().map_err(|e| error(Field::Hotkey, e))?;
        }
        let kind = kind
            .ok_or_else(|| error(Field::Action, format!("動作「{}」には対応していません", setting.action)))?;
        if kind == ActionKind::Block && matches!(trigger, Trigger::Typed { .. }) {
            return Err(error(
                Field::Action,
                "文字の入力をきっかけにするときは、「何もしない」は使えません",
            ));
        }
        let name = setting.name.trim();
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(error(Field::Name, format!("名前は {MAX_NAME_CHARS} 文字までにしてください")));
        }
        if name.chars().any(char::is_control) {
            return Err(error(Field::Name, "名前には改行やタブを入れられません"));
        }
        let value = setting.value.trim();
        let action = match kind {
            ActionKind::SendKeys => {
                Action::SendKeys(parse_key_sequence(value).map_err(|e| error(Field::Value, e))?)
            }
            ActionKind::TypeText => {
                // 入力する文字は前後の空白や改行も意味があるので、そのまま使う。
                if setting.value.is_empty() {
                    return Err(error(Field::Value, "入力する文字を書いてください"));
                }
                if setting.value.chars().count() > MAX_TEXT_CHARS {
                    return Err(error(
                        Field::Value,
                        format!("入力する文字は {MAX_TEXT_CHARS} 文字までにしてください"),
                    ));
                }
                Action::TypeText {
                    text: setting.value.clone(),
                    paste: input_is_paste(&setting.input),
                }
            }
            ActionKind::Run => {
                if value.is_empty() {
                    return Err(error(Field::Value, "開くもの（プログラム・ファイル・URL）を書いてください"));
                }
                Action::Run {
                    target: value.trim_matches('"').to_string(),
                    args: setting.args.trim().to_string(),
                }
            }
            ActionKind::PastePlain => Action::PastePlain,
            ActionKind::PasteTransform => {
                let transforms =
                    text_transform::parse_list(value).map_err(|e| error(Field::Value, e))?;
                if transforms.is_empty() {
                    return Err(error(Field::Value, "整え方を 1 つ以上選んでください"));
                }
                Action::PasteTransform(transforms)
            }
            ActionKind::PasteSnippet => {
                if value.is_empty() {
                    return Err(error(Field::Value, "貼り付ける定型文の名前を書いてください"));
                }
                Action::PasteSnippet(value.to_string())
            }
            ActionKind::ClipboardHistory => Action::ClipboardHistory,
            ActionKind::ToggleTopmost => Action::ToggleTopmost,
            ActionKind::ShowList => Action::ShowList,
            ActionKind::Macro => {
                Action::Macro(macros::compile_steps(&setting.steps).map_err(|e| error(Field::Steps, e))?)
            }
            ActionKind::RemapKey => {
                if value.is_empty() {
                    return Err(error(Field::Value, "置き換え先のキーを書いてください（例: Ctrl、Esc）"));
                }
                let to = Hotkey::parse(value).map_err(|e| error(Field::Value, e))?;
                let same = match &trigger {
                    Trigger::Key { hotkey, .. } => *hotkey == to,
                    Trigger::ModifierAlone { vk } => !to.has_modifiers() && *vk == to.vk,
                    _ => false,
                };
                if same {
                    return Err(error(Field::Value, "同じキーには置き換えられません"));
                }
                Action::RemapKey { to }
            }
            ActionKind::Block => Action::Block,
        };
        Ok(Rule {
            name: name.to_string(),
            trigger,
            apps: remap_logic::normalize_app_list(&setting.apps),
            exclude_apps: remap_logic::normalize_app_list(&setting.exclude_apps),
            action,
        })
    }

    /// きっかけの修飾キーとキーの組み合わせ（キーとマウスのきっかけ。マウスでは `vk` は 0）。
    /// ほかのきっかけでは、何も含まない組み合わせ（[`Hotkey::NONE`]）。
    ///
    /// 動作を実行する前に、押されたままの修飾キーを離すために使う。
    pub fn hotkey(&self) -> Hotkey {
        match &self.trigger {
            Trigger::Key { hotkey, .. } | Trigger::Mouse { hotkey, .. } => *hotkey,
            _ => Hotkey::NONE,
        }
    }

    /// このアプリで効くか（`process` は大文字小文字を区別しない）。
    ///
    /// 除くアプリにあれば効かない。対象アプリが空なら（除くアプリ以外の）すべてのアプリで効く。
    pub fn applies_to(&self, process: Option<&str>) -> bool {
        if process.is_some_and(|p| remap_logic::is_target_app(p, &self.exclude_apps)) {
            return false;
        }
        if self.apps.is_empty() {
            return true;
        }
        process.is_some_and(|p| remap_logic::is_target_app(p, &self.apps))
    }
}

/// 「キーを別のキーに置き換える」のきっかけとして使えるかを確かめる。修飾キーを組み合わせない
/// 1 つのキー（文字のキーでもよい）か、修飾キーだけ。
fn validate_remap_trigger(trigger: &Trigger) -> Result<(), String> {
    let ok = match trigger {
        Trigger::Key { hotkey, .. } => !hotkey.has_modifiers() && remap_logic::key_name(hotkey.vk).is_some(),
        Trigger::ModifierAlone { vk } => is_modifier_alone_vk(*vk),
        _ => false,
    };
    if ok {
        return Ok(());
    }
    let what = match trigger {
        Trigger::Key { .. } => "修飾キーとの組み合わせ",
        other => other.kind_name(),
    };
    Err(format!(
        "「キーを別のキーに置き換える」では、きっかけに{what}は使えません（修飾キーを組み合わせない 1 つのキーか、RAlt のような修飾キーだけにしてください）"
    ))
}

/// アプリの範囲（対象アプリと除くアプリ。どちらも [`remap_logic::normalize_app_list`] でそろえたもの）。
struct Scope<'a> {
    apps: &'a [String],
    exclude: &'a [String],
}

impl Scope<'_> {
    fn contains(&self, app: &str) -> bool {
        (self.apps.is_empty() || remap_logic::is_target_app(app, self.apps))
            && !remap_logic::is_target_app(app, self.exclude)
    }

    /// 2 つの範囲が重なる（両方で効くアプリがある）か。対象アプリが空なら、除くアプリ以外の
    /// すべてのアプリ（数え切れないので、両方とも空なら必ず重なる）。
    fn overlaps(&self, other: &Scope) -> bool {
        let candidates = if !self.apps.is_empty() {
            self.apps
        } else if !other.apps.is_empty() {
            other.apps
        } else {
            return true;
        };
        candidates.iter().any(|app| self.contains(app) && other.contains(app))
    }
}

impl Rule {
    fn scope(&self) -> Scope<'_> {
        Scope {
            apps: &self.apps,
            exclude: &self.exclude_apps,
        }
    }
}

/// 「文字を入力する」の入れ方が「まとめて貼り付ける」か。`"keys"` のときだけ 1 文字ずつにし、
/// それ以外（空・知らない値を含む）はまとめて貼り付ける。
pub fn input_is_paste(input: &str) -> bool {
    !input.trim().eq_ignore_ascii_case("keys")
}

/// 有効な割り当てだけを読み取る。読めないものは飛ばし、その理由を 2 つ目に返す（記録用）。
pub fn compile(settings: &[HotkeyRuleSetting]) -> (Vec<Rule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut problems = Vec::new();
    for (i, setting) in settings.iter().enumerate() {
        if !setting.enabled {
            continue;
        }
        match Rule::from_setting(setting) {
            Ok(rule) => rules.push(rule),
            Err(e) => problems.push(format!(
                "キー割り当て {}（{}）を使えません: {}",
                i + 1,
                setting.hotkey,
                e.message
            )),
        }
    }
    (rules, problems)
}

/// クリップボードの履歴の一覧を出す割り当てがあるか（あれば、設定の履歴が OFF でも記録する）。
pub fn opens_history(rules: &[Rule]) -> bool {
    rules.iter().any(|r| r.action == Action::ClipboardHistory)
}

/// 送るキーの列（`"Ctrl+Alt+V, V, Enter"`）を読む。
pub fn parse_key_sequence(text: &str) -> Result<Vec<Hotkey>, String> {
    let keys: Vec<Hotkey> = text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(Hotkey::parse)
        .collect::<Result<_, _>>()?;
    if keys.is_empty() {
        return Err("送るキーを書いてください（例: Ctrl+Alt+V, V, Enter）".into());
    }
    if keys.len() > MAX_KEY_SEQUENCE {
        return Err(format!("送るキーは {MAX_KEY_SEQUENCE} 個までにしてください"));
    }
    Ok(keys)
}

/// 送るキーの列を、読み戻せる形の文字列にする。
pub fn format_key_sequence(keys: &[Hotkey]) -> String {
    keys.iter().map(Hotkey::format).collect::<Vec<_>>().join(", ")
}

/// 日付・時刻（PC の時刻）。
#[derive(Debug, Clone, Copy)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
}

/// 入力する文字の `{date}` などを置き換える。知らない `{...}` はそのまま残す。
pub fn expand_placeholders(text: &str, now: &LocalTime) -> String {
    let date = format!("{:04}/{:02}/{:02}", now.year, now.month, now.day);
    let time = format!("{:02}:{:02}", now.hour, now.minute);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix("{{") {
            out.push('{');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("}}") {
            out.push('}');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{datetime}") {
            out.push_str(&date);
            out.push(' ');
            out.push_str(&time);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{date}") {
            out.push_str(&date);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{time}") {
            out.push_str(&time);
            rest = r;
        } else {
            // 置き換えない { や } はそのまま。
            out.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// 一覧に出す 1 行の説明。例: `Ctrl+Alt+V → 書式なしで貼り付け（EXCEL.EXE）`
///
/// 名前があれば先頭に `名前: ` を付ける。マクロは `マクロ（3 手順）` と出す。
pub fn describe(setting: &HotkeyRuleSetting) -> String {
    let mut text = String::new();
    if !setting.enabled {
        text.push_str("［停止中］");
    }
    let rule = Rule::from_setting(setting);
    if rule.is_err() {
        text.push_str("［誤りあり］");
    }
    let name = setting.name.trim();
    if !name.is_empty() {
        text.push_str(name);
        text.push_str(": ");
    }
    let trigger = Trigger::parse(&setting.hotkey)
        .map(|t| t.describe())
        .unwrap_or_else(|_| setting.hotkey.clone());
    text.push_str(&trigger);
    text.push_str(" → ");
    match ActionKind::from_setting(&setting.action) {
        Some(ActionKind::Macro) => {
            text.push_str(&format!("マクロ（{} 手順）", setting.steps.len()));
        }
        Some(kind) => {
            text.push_str(kind.info().name);
            let value = setting.value.trim();
            if kind.info().uses_transforms {
                if let Ok(transforms) = text_transform::parse_list(value) {
                    text.push_str(&format!("（{} 種類）", transforms.len()));
                }
            } else if kind.info().value_label.is_some() && !value.is_empty() {
                // 長い内容や改行は一覧では短くする。
                let one_line: String = value.lines().next().unwrap_or("").chars().take(24).collect();
                let cut = value.chars().count() > one_line.chars().count();
                text.push_str(&format!("「{one_line}{}」", if cut { "…" } else { "" }));
            }
        }
        None => text.push_str(&setting.action),
    }
    let apps = remap_logic::normalize_app_list(&setting.apps);
    if !apps.is_empty() {
        text.push_str(&format!("（{}）", apps.join("、")));
    }
    let exclude = remap_logic::normalize_app_list(&setting.exclude_apps);
    if !exclude.is_empty() {
        text.push_str(&format!("（{} 以外）", exclude.join("、")));
    }
    text
}

/// 「キー割り当ての一覧」に出す文。値貼り付けのキーと、すべてのキー割り当て（停止中・誤りありも
/// 印を付けて）を並べる。`remap_apps` は実際に効く対象アプリ。
pub fn list_text(
    remap: (Hotkey, &[String], bool),
    rules_on: bool,
    settings: &[HotkeyRuleSetting],
) -> String {
    let (remap_key, remap_apps, remap_on) = remap;
    let mut text = String::from("値貼り付け\n");
    text.push_str(&format!(
        "    {}{} → 値貼り付け（Ctrl+Shift+V）（{}）\n",
        if remap_on { "" } else { "［停止中］" },
        remap_key.format(),
        remap_apps.join("、")
    ));
    text.push_str(if rules_on {
        "\nキー割り当て\n"
    } else {
        "\nキー割り当て（すべて停止中）\n"
    });
    if settings.is_empty() {
        text.push_str("    （ありません）\n");
    }
    for setting in settings {
        text.push_str(&format!("    {}\n", describe(setting)));
    }
    text.trim_end().to_string()
}

/// 有効で読めるキー割り当てのうち、`hotkey` をきっかけ（キー。左右は問わない）に使っているものの
/// 番号（1 から）を返す。
pub fn find_key_in_rules(settings: &[HotkeyRuleSetting], hotkey: Hotkey) -> Option<usize> {
    settings
        .iter()
        .enumerate()
        .filter(|(_, s)| s.enabled)
        .find(|(_, s)| {
            Rule::from_setting(s)
                .is_ok_and(|r| matches!(r.trigger, Trigger::Key { hotkey: h, .. } if h == hotkey))
        })
        .map(|(i, _)| i + 1)
}

/// 有効で読めるキー割り当てのうち、`key` の 2 回押しをきっかけに使っているものの番号（1 から）を
/// 返す（クリップボードの履歴を 2 回押しで出すときは、履歴が先に効くので使われない）。
pub fn find_double_in_rules(settings: &[HotkeyRuleSetting], key: DoubleKey) -> Option<usize> {
    settings
        .iter()
        .enumerate()
        .filter(|(_, s)| s.enabled)
        .find(|(_, s)| Rule::from_setting(s).is_ok_and(|r| r.trigger == Trigger::Double(key)))
        .map(|(i, _)| i + 1)
}

/// 同じきっかけで同じアプリに効く割り当てがあれば、その説明を返す。
///
/// `remap` は値貼り付けのキーと対象アプリ（こちらが先に効くので、重なるとキー割り当ては効かない。
/// 値貼り付けは修飾キーの左右を問わないので、左右を指定した割り当ても重なる）。
/// 有効で、読める割り当てだけを調べる。
pub fn find_conflict(
    settings: &[HotkeyRuleSetting],
    remap: (Hotkey, &[String]),
) -> Option<String> {
    let rules: Vec<(usize, Rule)> = settings
        .iter()
        .enumerate()
        .filter(|(_, s)| s.enabled)
        .filter_map(|(i, s)| Rule::from_setting(s).ok().map(|r| (i, r)))
        .collect();
    let (remap_key, remap_apps) = remap;
    let remap_scope = Scope {
        apps: remap_apps,
        exclude: &[],
    };
    for (i, rule) in &rules {
        let same_key = matches!(rule.trigger, Trigger::Key { hotkey, .. } if hotkey == remap_key);
        if same_key && rule.scope().overlaps(&remap_scope) {
            return Some(format!(
                "{} 番目の割り当て（{}）は、値貼り付けのキーと同じです。値貼り付けが先に効くため、\
                 この割り当ては使われません。別のキーにするか、設定画面で値貼り付けのキーを変えてください。",
                i + 1,
                rule.trigger.describe()
            ));
        }
    }
    for (n, (i, a)) in rules.iter().enumerate() {
        for (j, b) in &rules[n + 1..] {
            if a.trigger.conflicts_with(&b.trigger) && a.scope().overlaps(&b.scope()) {
                let what = if matches!(a.trigger, Trigger::Key { .. }) {
                    "キー"
                } else {
                    "きっかけ"
                };
                return Some(format!(
                    "{} 番目と {} 番目の割り当てが、同じ{what}（{}）で同じアプリに効きます。\
                     上にある {} 番目だけが使われます。{what}か対象アプリを変えてください。",
                    i + 1,
                    j + 1,
                    a.trigger.describe(),
                    i + 1
                ));
            }
        }
    }
    None
}

/// `index` 番目（0 から）の割り当てと、同じきっかけで同じアプリに効く、ほかの有効な割り当ての
/// 位置（0 から。前後どちらでもよく、いちばん前のもの）を返す。
///
/// きっかけの重なりは [`Trigger::conflicts_with`]、アプリの範囲は対象アプリと除くアプリで
/// 比べる（対象アプリが空ならすべてのアプリ。対象アプリが重ならない 2 つは重ならない）。
/// `index` の割り当てが読めないときや、範囲の外のときは `None`。`index` の割り当て自身が
/// 止めてあっても調べる（編集中の割り当てを確かめるため）。
pub fn find_trigger_conflict(settings: &[HotkeyRuleSetting], index: usize) -> Option<usize> {
    let subject = Rule::from_setting(settings.get(index)?).ok()?;
    settings
        .iter()
        .enumerate()
        .filter(|(i, s)| *i != index && s.enabled)
        .find(|(_, s)| {
            Rule::from_setting(s).is_ok_and(|other| {
                subject.trigger.conflicts_with(&other.trigger) && subject.scope().overlaps(&other.scope())
            })
        })
        .map(|(i, _)| i)
}

/// 有効な割り当てどうしで、同じきっかけで同じアプリに効くいちばん前の組（0 から。上にあるほうが先）。
pub fn first_overlap(settings: &[HotkeyRuleSetting]) -> Option<(usize, usize)> {
    settings
        .iter()
        .enumerate()
        .filter(|(_, s)| s.enabled)
        .find_map(|(i, _)| find_trigger_conflict(settings, i).map(|j| (i.min(j), i.max(j))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_enabled_history_rules_open_the_history() {
        let mut rule = setting("Ctrl+Alt+J", "clipboard_history", "");
        let block = setting("Ctrl+Alt+K", "block", "");
        assert!(!opens_history(&compile(std::slice::from_ref(&block)).0));
        assert!(opens_history(&compile(&[block, rule.clone()]).0));
        rule.enabled = false;
        assert!(!opens_history(&compile(&[rule]).0));
    }

    fn setting(hotkey: &str, action: &str, value: &str) -> HotkeyRuleSetting {
        HotkeyRuleSetting {
            hotkey: hotkey.into(),
            action: action.into(),
            value: value.into(),
            ..Default::default()
        }
    }

    #[test]
    fn reads_each_action() {
        let r = Rule::from_setting(&setting("Ctrl+Alt+V", "paste_plain", "")).unwrap();
        assert_eq!(r.action, Action::PastePlain);
        let r = Rule::from_setting(&setting("F9", "send_keys", "Ctrl+Alt+V, V, Enter")).unwrap();
        assert_eq!(
            r.action,
            Action::SendKeys(parse_key_sequence("Ctrl+Alt+V,V,Enter").unwrap())
        );
        let r = Rule::from_setting(&setting("Win+Shift+T", "toggle_topmost", "")).unwrap();
        assert_eq!(r.action, Action::ToggleTopmost);
        let mut s = setting("Ctrl+Alt+N", "run", " \"C:\\Tools\\My App.exe\" ");
        s.args = " --new ".into();
        let r = Rule::from_setting(&s).unwrap();
        assert_eq!(
            r.action,
            Action::Run {
                target: "C:\\Tools\\My App.exe".into(),
                args: "--new".into()
            }
        );
        let r = Rule::from_setting(&setting("Ctrl+Alt+D", "type_text", " {date} \n")).unwrap();
        assert_eq!(
            r.action,
            Action::TypeText {
                text: " {date} \n".into(),
                paste: true
            }
        );
        let mut s = setting("Ctrl+Alt+D", "type_text", "abc");
        s.input = "keys".into();
        assert_eq!(
            Rule::from_setting(&s).unwrap().action,
            Action::TypeText {
                text: "abc".into(),
                paste: false
            }
        );
        let r = Rule::from_setting(&setting("F1", "block", "")).unwrap();
        assert_eq!(r.action, Action::Block);
    }

    #[test]
    fn reports_the_field_in_error() {
        let e = Rule::from_setting(&setting("B", "block", "")).unwrap_err();
        assert_eq!(e.field, Field::Hotkey);
        let e = Rule::from_setting(&setting("Ctrl+Q", "fly", "")).unwrap_err();
        assert_eq!(e.field, Field::Action);
        let e = Rule::from_setting(&setting("Ctrl+Q", "send_keys", "Ctrl+Nope")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let e = Rule::from_setting(&setting("Ctrl+Q", "type_text", "")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let e = Rule::from_setting(&setting("Ctrl+Q", "run", "  ")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let long = "あ".repeat(MAX_TEXT_CHARS + 1);
        assert!(Rule::from_setting(&setting("Ctrl+Q", "type_text", &long)).is_err());
    }

    #[test]
    fn key_sequence() {
        assert_eq!(
            format_key_sequence(&parse_key_sequence(" ctrl+alt+v ,v,,enter ").unwrap()),
            "Ctrl+Alt+V, V, Enter"
        );
        assert!(parse_key_sequence("").is_err());
        assert!(parse_key_sequence(" , ").is_err());
        let many = vec!["A"; MAX_KEY_SEQUENCE + 1].join(",");
        assert!(parse_key_sequence(&many).is_err());
    }

    #[test]
    fn compile_skips_disabled_and_broken() {
        let mut off = setting("Ctrl+Alt+V", "paste_plain", "");
        off.enabled = false;
        let (rules, problems) = compile(&[
            off,
            setting("Ctrl+Alt+P", "paste_plain", ""),
            setting("X", "paste_plain", ""),
        ]);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].hotkey().format(), "Ctrl+Alt+P");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("キー割り当て 3"));
    }

    #[test]
    fn scope() {
        let mut s = setting("Ctrl+Alt+P", "paste_plain", "");
        let r = Rule::from_setting(&s).unwrap();
        assert!(r.applies_to(None));
        assert!(r.applies_to(Some("anything.exe")));
        s.apps = vec!["excel".into()];
        let r = Rule::from_setting(&s).unwrap();
        assert_eq!(r.apps, ["EXCEL.EXE"]);
        assert!(r.applies_to(Some("Excel.exe")));
        assert!(!r.applies_to(Some("notepad.exe")));
        assert!(!r.applies_to(None));
    }

    #[test]
    fn placeholders() {
        let now = LocalTime {
            year: 2026,
            month: 10,
            day: 5,
            hour: 9,
            minute: 7,
        };
        assert_eq!(expand_placeholders("{date}", &now), "2026/10/05");
        assert_eq!(expand_placeholders("時刻 {time}。", &now), "時刻 09:07。");
        assert_eq!(expand_placeholders("{datetime}", &now), "2026/10/05 09:07");
        assert_eq!(expand_placeholders("{{date}} {x} }{", &now), "{date} {x} }{");
        assert_eq!(expand_placeholders("改行\nそのまま", &now), "改行\nそのまま");
    }

    #[test]
    fn reads_new_actions() {
        let r = Rule::from_setting(&setting("Ctrl+Alt+H", "clipboard_history", "")).unwrap();
        assert_eq!(r.action, Action::ClipboardHistory);
        let r = Rule::from_setting(&setting("Ctrl+Alt+L", "show_list", "")).unwrap();
        assert_eq!(r.action, Action::ShowList);
        let r = Rule::from_setting(&setting("Ctrl+Alt+1", "paste_snippet", " 住所 ")).unwrap();
        assert_eq!(r.action, Action::PasteSnippet("住所".into()));
        let e = Rule::from_setting(&setting("Ctrl+Alt+1", "paste_snippet", "")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let r = Rule::from_setting(&setting("Ctrl+Alt+T", "paste_transform", "trim,zen_to_han"))
            .unwrap();
        assert_eq!(
            r.action,
            Action::PasteTransform(vec![Transform::ZenToHan, Transform::Trim])
        );
        let e = Rule::from_setting(&setting("Ctrl+Alt+T", "paste_transform", "")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let e = Rule::from_setting(&setting("Ctrl+Alt+T", "paste_transform", "fly")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        assert_eq!(
            describe(&setting("Ctrl+Alt+T", "paste_transform", "trim,zen_to_han")),
            "Ctrl+Alt+T → 文字を整えて貼り付け（2 種類）"
        );
    }

    #[test]
    fn list_shows_remap_and_rules() {
        let apps = vec!["EXCEL.EXE".to_string()];
        let mut stopped = setting("F9", "block", "");
        stopped.enabled = false;
        let text = list_text(
            (Hotkey::parse("Ctrl+B").unwrap(), &apps, true),
            true,
            &[setting("Ctrl+Alt+V", "paste_plain", ""), stopped],
        );
        assert_eq!(
            text,
            "値貼り付け\n    Ctrl+B → 値貼り付け（Ctrl+Shift+V）（EXCEL.EXE）\n\n\
             キー割り当て\n    Ctrl+Alt+V → 書式なしで貼り付け\n    ［停止中］F9 → 何もしない（キーを無効にする）"
        );
        let text = list_text((Hotkey::parse("Ctrl+B").unwrap(), &apps, false), false, &[]);
        assert!(text.contains("［停止中］Ctrl+B"));
        assert!(text.ends_with("キー割り当て（すべて停止中）\n    （ありません）"));
    }

    #[test]
    fn input_method() {
        assert!(input_is_paste("paste"));
        assert!(input_is_paste(""));
        assert!(input_is_paste("なにか"));
        assert!(!input_is_paste("keys"));
        assert!(!input_is_paste(" KEYS "));
    }

    #[test]
    fn describes_for_list() {
        let mut s = setting("ctrl+alt+v", "paste_plain", "");
        s.apps = vec!["excel".into()];
        assert_eq!(describe(&s), "Ctrl+Alt+V → 書式なしで貼り付け（EXCEL.EXE）");
        let mut s = setting("F9", "type_text", "とても長い定型文をここに書いておくと一覧では短くなります\n2 行目");
        s.enabled = false;
        assert_eq!(
            describe(&s),
            "［停止中］F9 → 文字を入力する「とても長い定型文をここに書いておくと一覧では短く…」"
        );
        assert!(describe(&setting("Q", "block", "")).starts_with("［誤りあり］Q → "));
    }

    #[test]
    fn conflicts() {
        let remap = Hotkey::parse("Ctrl+B").unwrap();
        let excel = vec!["EXCEL.EXE".to_string()];
        // 値貼り付けと同じキー・同じアプリ
        let mut s = setting("Ctrl+B", "block", "");
        assert!(find_conflict(&[s.clone()], (remap, &excel)).is_some());
        // アプリが違えばよい
        s.apps = vec!["notepad.exe".into()];
        assert!(find_conflict(&[s.clone()], (remap, &excel)).is_none());
        // 割り当て同士
        let a = setting("Ctrl+Alt+P", "paste_plain", "");
        let mut b = setting("Ctrl+Alt+P", "block", "");
        b.apps = vec!["excel".into()];
        let msg = find_conflict(&[a.clone(), b.clone()], (remap, &excel)).unwrap();
        assert!(msg.contains("1 番目と 2 番目"));
        // 片方が止めてあればよい
        b.enabled = false;
        assert!(find_conflict(&[a, b], (remap, &excel)).is_none());
    }

    // --- きっかけ ---

    fn parse(text: &str) -> Trigger {
        Trigger::parse(text).unwrap()
    }

    #[test]
    fn trigger_grammar_round_trips() {
        for (input, canonical) in [
            ("Ctrl+Alt+V", "Ctrl+Alt+V"),
            (" alt + ctrl + v ", "Ctrl+Alt+V"),
            ("rctrl+space", "RCtrl+Space"),
            ("Win+Shift+F13", "Shift+Win+F13"),
            ("LShift+RAlt+A", "LShift+RAlt+A"),
            ("lcontrol+windows+Left", "LCtrl+Win+Left"),
            ("nonconvert", "NonConvert"),
            ("F9", "F9"),
            ("RCtrl", "RCtrl"),
            ("lshift", "LShift"),
            ("Ctrl", "Ctrl"),
            ("control", "Ctrl"),
            ("RWin", "RWin"),
            ("ctrl+wheelup", "Ctrl+WheelUp"),
            ("MouseX1", "MouseX1"),
            ("mousemiddle", "MouseMiddle"),
            ("RShift+MouseX2", "RShift+MouseX2"),
            ("Alt+WheelDown", "Alt+WheelDown"),
            ("doublectrl", "DoubleCtrl"),
            ("DoubleShift", "DoubleShift"),
            ("DOUBLEALT", "DoubleAlt"),
            ("Typed:btw", "Typed:btw"),
            ("typed: ありがと ", "Typed:ありがと"),
            ("TYPEDEND:a+b", "TypedEnd:a+b"),
        ] {
            let t = parse(input);
            assert_eq!(t.format(), canonical, "{input}");
            assert_eq!(parse(canonical), t, "{input}");
        }
    }

    #[test]
    fn trigger_kinds() {
        assert_eq!(
            parse("RCtrl+Space"),
            Trigger::Key {
                hotkey: Hotkey::parse("Ctrl+Space").unwrap(),
                sides: ModSides {
                    ctrl: Side::Right,
                    ..ModSides::ANY
                }
            }
        );
        assert_eq!(parse("RCtrl"), Trigger::ModifierAlone { vk: 0xA3 });
        assert_eq!(parse("Shift"), Trigger::ModifierAlone { vk: 0x10 });
        assert_eq!(parse("LWin"), Trigger::ModifierAlone { vk: 0x5B });
        assert_eq!(
            parse("Ctrl+WheelUp"),
            Trigger::Mouse {
                button: MouseButtonTrigger::WheelUp,
                hotkey: Hotkey {
                    ctrl: true,
                    ..Hotkey::NONE
                },
                sides: ModSides::ANY
            }
        );
        assert_eq!(parse("DoubleShift"), Trigger::Double(Modifier::Shift));
        assert_eq!(
            parse("TypedEnd:btw"),
            Trigger::Typed {
                text: "btw".into(),
                on_terminator: true
            }
        );
        assert_eq!(parse("Typed:btw").kind_name(), "文字の入力");
        assert_eq!(parse("RCtrl").describe(), "RCtrl（単独）");
        assert_eq!(parse("DoubleAlt").describe(), "Alt を 2 回");
        assert_eq!(parse("Typed:btw").describe(), "「btw」と入力");
        assert_eq!(parse("TypedEnd:btw").describe(), "「btw」と入力して区切る");
        assert_eq!(parse("Ctrl+Alt+V").describe(), "Ctrl+Alt+V");
    }

    #[test]
    fn trigger_parse_errors() {
        let err = |text: &str| Trigger::parse(text).unwrap_err();
        assert!(err("").contains("指定されていません"));
        assert!(err("Ctrl+").contains("書き方が正しくありません"));
        assert!(err("Ctrl++B").contains("書き方が正しくありません"));
        assert_eq!(err("Super+B"), "修飾キー「super」には対応していません");
        assert!(err("Ctrl+NoSuchKey").contains("キー「NoSuchKey」には対応していません"));
        assert!(err("Ctrl+Shift").contains("修飾キーです"));
        assert!(err("Win").contains("LWin か RWin"));
        assert!(err("LCtrl+RCtrl+A").contains("左右"));
        assert!(err("Ctrl+DoubleShift").contains("組み合わせられません"));
        // 同じ書き方の重複はよい
        assert_eq!(parse("Ctrl+Control+B").format(), "Ctrl+B");
    }

    #[test]
    fn trigger_validation() {
        let ok = |text: &str| parse(text).validate().is_ok();
        // キーは以前と同じ決まり
        assert!(ok("Ctrl+Alt+V") && ok("F13") && ok("NonConvert") && ok("Pause") && ok("RCtrl+Space"));
        assert!(!ok("B") && !ok("Shift+B") && !ok("Enter"));
        assert_eq!(
            parse("B").validate().unwrap_err(),
            Hotkey::parse("B").unwrap().validate_trigger().unwrap_err()
        );
        // 修飾キーだけ・2 回押しはよい
        assert!(ok("RCtrl") && ok("Ctrl") && ok("RWin") && ok("DoubleCtrl"));
        // マウス: ボタンは単独でよく、ホイールは修飾キーが要る
        assert!(ok("MouseMiddle") && ok("MouseX1") && ok("MouseX2") && ok("Ctrl+WheelUp") && ok("Shift+WheelDown"));
        assert!(!ok("WheelUp") && !ok("WheelDown"));
        // 文字の入力
        assert!(ok("Typed:ab") && ok(&format!("Typed:{}", "あ".repeat(MAX_TYPED_CHARS))));
        assert!(!ok("Typed:a") && !ok("Typed:") && !ok(&format!("Typed:{}", "a".repeat(MAX_TYPED_CHARS + 1))));
        assert!(Trigger::Typed {
            text: "a\tb".into(),
            on_terminator: false
        }
        .validate()
        .is_err());
        assert!(Trigger::Typed {
            text: " ab".into(),
            on_terminator: true
        }
        .validate()
        .is_err());
        assert!(ok("Typed:a b"));
        // 組み合わせに含まない修飾キーに左右を付けたものは不可（解析ではできない形）
        let odd = Trigger::Key {
            hotkey: Hotkey::parse("F1").unwrap(),
            sides: ModSides {
                alt: Side::Left,
                ..ModSides::ANY
            },
        };
        assert!(odd.validate().is_err());
        assert!(Trigger::ModifierAlone { vk: 0x41 }.validate().is_err());
    }

    #[test]
    fn trigger_conflicts() {
        let c = |a: &str, b: &str| {
            let (a, b) = (parse(a), parse(b));
            assert_eq!(a.conflicts_with(&b), b.conflicts_with(&a));
            a.conflicts_with(&b)
        };
        assert!(c("Ctrl+Alt+V", "alt+ctrl+v"));
        assert!(!c("Ctrl+Alt+V", "Ctrl+V"));
        assert!(!c("Ctrl+Alt+V", "Ctrl+Alt+B"));
        // 左右どちらでもよいは、左だけ・右だけと重なる。左と右は重ならない
        assert!(c("Ctrl+A", "RCtrl+A"));
        assert!(c("LCtrl+A", "Ctrl+A"));
        assert!(!c("LCtrl+A", "RCtrl+A"));
        assert!(c("LCtrl+Shift+A", "Ctrl+LShift+A"));
        assert!(!c("LCtrl+LShift+A", "Ctrl+RShift+A"));
        // 修飾キーだけ
        assert!(c("RCtrl", "RCtrl"));
        assert!(c("Ctrl", "LCtrl"));
        assert!(!c("LCtrl", "RCtrl"));
        assert!(!c("Ctrl", "Shift"));
        assert!(!c("LWin", "RWin"));
        // マウス
        assert!(c("Ctrl+WheelUp", "Ctrl+WheelUp"));
        assert!(!c("Ctrl+WheelUp", "Ctrl+WheelDown"));
        assert!(!c("Ctrl+WheelUp", "Alt+WheelUp"));
        assert!(c("MouseX1", "MouseX1"));
        assert!(!c("RCtrl+MouseX1", "LCtrl+MouseX1"));
        // 2 回押し（修飾キーだけとも重なる）
        assert!(c("DoubleCtrl", "DoubleCtrl"));
        assert!(!c("DoubleCtrl", "DoubleShift"));
        assert!(c("DoubleCtrl", "RCtrl"));
        assert!(!c("DoubleCtrl", "Shift"));
        // 文字の入力（片方がもう片方の終わりと同じなら重なる）
        assert!(c("Typed:btw", "Typed:btw"));
        assert!(c("Typed:btw", "TypedEnd:abtw"));
        assert!(!c("Typed:btw", "Typed:btx"));
        assert!(!c("Typed:BTW", "Typed:btw"));
        // すぐに入れるほうが、もう片方の途中に含まれる（打っている途中で先に当てはまる）
        assert!(c("Typed:btw", "Typed:bt"));
        assert!(c("Typed:ab", "Typed:abc"));
        assert!(c("Typed:ab", "TypedEnd:abx"));
        assert!(c("Typed:b", "TypedEnd:abc"));
        // 区切りで入れるもの同士は、終わりが同じときだけ
        assert!(!c("TypedEnd:ab", "TypedEnd:abc"));
        assert!(c("TypedEnd:bc", "TypedEnd:abc"));
        // 区切りで入れるほうが短くても、すぐに入れるほうを先に打ち終えるので重ならない
        assert!(!c("TypedEnd:ab", "Typed:abc"));
        // 種類が違えば重ならない
        assert!(!c("Ctrl+A", "Typed:ctrla"));
        assert!(!c("F1", "MouseX1"));
        assert!(!c("Ctrl+Space", "Ctrl"));
    }

    #[test]
    fn finds_double_tap_rules() {
        let rule = |hotkey: &str, enabled: bool| HotkeyRuleSetting {
            hotkey: hotkey.into(),
            action: "paste_plain".into(),
            enabled,
            ..Default::default()
        };
        let rules = [
            rule("DoubleCtrl", false),
            rule("Ctrl", true),
            rule("DoubleShift", true),
            rule("DoubleCtrl", true),
        ];
        assert_eq!(find_double_in_rules(&rules, Modifier::Ctrl), Some(4));
        assert_eq!(find_double_in_rules(&rules, Modifier::Shift), Some(3));
        assert_eq!(find_double_in_rules(&rules, Modifier::Alt), None);
    }

    #[test]
    fn mod_sides_restricted_to_checked_modifiers() {
        let sides = ModSides {
            ctrl: Side::Right,
            shift: Side::Left,
            ..ModSides::ANY
        };
        let flags = Hotkey {
            ctrl: true,
            ..Hotkey::NONE
        };
        assert_eq!(
            sides.restricted_to(&flags),
            ModSides {
                ctrl: Side::Right,
                ..ModSides::ANY
            }
        );
        assert_eq!(sides.restricted_to(&Hotkey::NONE), ModSides::ANY);
        assert!(sides.restricted_to(&flags).fits(&flags));
    }

    // --- 新しい動作と割り当ての情報 ---

    fn step(kind: &str) -> macros::MacroStepSetting {
        macros::MacroStepSetting {
            r#type: kind.into(),
            ..Default::default()
        }
    }

    #[test]
    fn actions_table_is_consistent() {
        for (i, a) in ACTIONS.iter().enumerate() {
            assert_eq!(ActionKind::from_setting(a.key), Some(a.kind));
            assert_eq!(a.kind.info().key, a.key);
            for b in &ACTIONS[i + 1..] {
                assert_ne!(a.key, b.key);
            }
        }
        let info = ActionKind::Macro.info();
        assert_eq!(info.key, "macro");
        assert!(info.uses_steps && info.value_label.is_none());
        assert_eq!(ActionKind::RemapKey.info().key, "remap_key");
        assert!(ActionKind::RemapKey.info().value_label.is_some());
    }

    #[test]
    fn reads_macro() {
        let mut s = setting("Ctrl+Alt+M", "macro", "");
        s.steps = vec![
            macros::MacroStepSetting {
                value: "Ctrl+A".into(),
                ..step("key")
            },
            macros::MacroStepSetting {
                ms: 200,
                ..step("wait")
            },
        ];
        let r = Rule::from_setting(&s).unwrap();
        assert_eq!(
            r.action,
            Action::Macro(vec![
                Step::Key {
                    hotkey: Hotkey::parse("Ctrl+A").unwrap(),
                    hold_ms: 0
                },
                Step::Wait { ms: 200 }
            ])
        );
        assert_eq!(describe(&s), "Ctrl+Alt+M → マクロ（2 手順）");
        // 手順の誤りは手順の欄を指す
        s.steps.push(step("fly"));
        let e = Rule::from_setting(&s).unwrap_err();
        assert_eq!(e.field, Field::Steps);
        assert!(e.message.starts_with("手順 3: "), "{}", e.message);
        s.steps.clear();
        assert_eq!(Rule::from_setting(&s).unwrap_err().field, Field::Steps);
        assert!(describe(&s).starts_with("［誤りあり］Ctrl+Alt+M → マクロ（0 手順）"));
        // マウス・2 回押し・文字の入力・修飾キーだけでも使える
        s.steps = vec![step("paste_plain")];
        for trigger in ["MouseX1", "DoubleShift", "Typed:btw", "RCtrl", "Ctrl+WheelUp"] {
            s.hotkey = trigger.into();
            assert!(Rule::from_setting(&s).is_ok(), "{trigger}");
        }
    }

    #[test]
    fn reads_remap_key() {
        let r = Rule::from_setting(&setting("CapsLock", "remap_key", "Ctrl")).unwrap();
        assert_eq!(
            r.action,
            Action::RemapKey {
                to: Hotkey::parse("Ctrl").unwrap()
            }
        );
        // 置き換えでは、文字のキーや修飾キーだけもきっかけにできる
        assert!(Rule::from_setting(&setting("Semicolon", "remap_key", "Enter")).is_ok());
        assert!(Rule::from_setting(&setting("RAlt", "remap_key", "Kanji")).is_ok());
        assert!(Rule::from_setting(&setting("NonConvert", "remap_key", "Esc")).is_ok());
        // 修飾キーとの組み合わせ・マウス・2 回押し・文字の入力は不可
        for trigger in ["Ctrl+J", "MouseX1", "Ctrl+WheelUp", "DoubleCtrl", "Typed:btw"] {
            let e = Rule::from_setting(&setting(trigger, "remap_key", "Down")).unwrap_err();
            assert_eq!(e.field, Field::Hotkey, "{trigger}");
            assert!(e.message.contains("置き換える"), "{}", e.message);
        }
        // 置き換え先の誤り
        let e = Rule::from_setting(&setting("CapsLock", "remap_key", "")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let e = Rule::from_setting(&setting("CapsLock", "remap_key", "Nope")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        let e = Rule::from_setting(&setting("CapsLock", "remap_key", "capslock")).unwrap_err();
        assert_eq!(e.message, "同じキーには置き換えられません");
        let e = Rule::from_setting(&setting("RCtrl", "remap_key", "RCtrl")).unwrap_err();
        assert_eq!(e.field, Field::Value);
        // 置き換えでないときは、文字のキーは以前どおり不可
        assert_eq!(Rule::from_setting(&setting("A", "send_keys", "B")).unwrap_err().field, Field::Hotkey);
        assert_eq!(
            describe(&setting("CapsLock", "remap_key", "Ctrl")),
            "CapsLock → キーを別のキーに置き換える「Ctrl」"
        );
    }

    #[test]
    fn trigger_and_action_combinations() {
        // 文字の入力で「何もしない」は不可
        let e = Rule::from_setting(&setting("Typed:btw", "block", "")).unwrap_err();
        assert_eq!(e.field, Field::Action);
        // マウス・2 回押しで「何もしない」はよい
        assert!(Rule::from_setting(&setting("MouseX1", "block", "")).is_ok());
        assert!(Rule::from_setting(&setting("DoubleAlt", "block", "")).is_ok());
        // 文字の入力で文字を入れる
        let r = Rule::from_setting(&setting("TypedEnd:addr", "type_text", "東京都")).unwrap();
        assert_eq!(
            r.trigger,
            Trigger::Typed {
                text: "addr".into(),
                on_terminator: true
            }
        );
        assert_eq!(r.hotkey(), Hotkey::NONE);
        // マウスのきっかけの修飾キーは hotkey() で分かる
        let r = Rule::from_setting(&setting("Ctrl+Shift+WheelUp", "send_keys", "PageUp")).unwrap();
        assert!(r.hotkey().ctrl && r.hotkey().shift && r.hotkey().vk == 0);
        // きっかけの誤りは、動作が知らないものでも先に知らせる（以前と同じ順）
        assert_eq!(Rule::from_setting(&setting("B", "fly", "")).unwrap_err().field, Field::Hotkey);
        assert_eq!(Rule::from_setting(&setting("WheelUp", "block", "")).unwrap_err().field, Field::Hotkey);
    }

    #[test]
    fn name_and_describe() {
        let mut s = setting("Ctrl+Alt+V", "paste_plain", "");
        s.name = " 書式なし ".into();
        s.memo = "メモは動作に関係しない\n2 行目".into();
        let r = Rule::from_setting(&s).unwrap();
        assert_eq!(r.name, "書式なし");
        assert_eq!(describe(&s), "書式なし: Ctrl+Alt+V → 書式なしで貼り付け");
        s.name = "あ".repeat(MAX_NAME_CHARS + 1);
        assert_eq!(Rule::from_setting(&s).unwrap_err().field, Field::Name);
        s.name = "1 行目\n2 行目".into();
        assert_eq!(Rule::from_setting(&s).unwrap_err().field, Field::Name);
        let mut s = setting("RCtrl", "send_keys", "Kanji");
        s.exclude_apps = vec!["notepad".into()];
        assert_eq!(describe(&s), "RCtrl（単独） → キーを送る「Kanji」（NOTEPAD.EXE 以外）");
        assert_eq!(
            describe(&setting("DoubleShift", "clipboard_history", "")),
            "Shift を 2 回 → クリップボードの履歴から貼り付け"
        );
    }

    #[test]
    fn exclude_apps_scope() {
        let mut s = setting("Ctrl+Alt+P", "paste_plain", "");
        s.exclude_apps = vec!["notepad".into()];
        let r = Rule::from_setting(&s).unwrap();
        assert_eq!(r.exclude_apps, ["NOTEPAD.EXE"]);
        assert!(r.applies_to(Some("excel.exe")));
        assert!(!r.applies_to(Some("Notepad.exe")));
        // アプリが分からないときは、対象アプリが空なら効く
        assert!(r.applies_to(None));
        s.apps = vec!["excel".into(), "notepad".into()];
        let r = Rule::from_setting(&s).unwrap();
        assert!(r.applies_to(Some("EXCEL.EXE")));
        assert!(!r.applies_to(Some("NOTEPAD.EXE")));
        assert!(!r.applies_to(Some("WINWORD.EXE")));
        assert!(!r.applies_to(None));
    }

    #[test]
    fn finds_trigger_conflicts() {
        let with_apps = |trigger: &str, apps: &[&str], exclude: &[&str]| {
            let mut s = setting(trigger, "paste_plain", "");
            s.apps = apps.iter().map(|a| a.to_string()).collect();
            s.exclude_apps = exclude.iter().map(|a| a.to_string()).collect();
            s
        };
        // すべてのアプリ同士
        let list = [
            with_apps("Ctrl+Alt+V", &[], &[]),
            with_apps("F9", &[], &[]),
            with_apps("alt+ctrl+v", &[], &[]),
        ];
        assert_eq!(find_trigger_conflict(&list, 0), Some(2));
        assert_eq!(find_trigger_conflict(&list, 2), Some(0));
        assert_eq!(find_trigger_conflict(&list, 1), None);
        assert_eq!(find_trigger_conflict(&list, 9), None);
        // 対象アプリが重ならなければよい
        let list = [with_apps("F9", &["excel"], &[]), with_apps("F9", &["winword"], &[])];
        assert_eq!(find_trigger_conflict(&list, 0), None);
        // 片方がすべてのアプリなら重なる。ただし、そのアプリを除いていれば重ならない
        let list = [with_apps("F9", &["excel"], &[]), with_apps("F9", &[], &[])];
        assert_eq!(find_trigger_conflict(&list, 0), Some(1));
        let list = [with_apps("F9", &["excel"], &[]), with_apps("F9", &[], &["EXCEL.EXE"])];
        assert_eq!(find_trigger_conflict(&list, 0), None);
        let list = [with_apps("F9", &["excel", "winword"], &[]), with_apps("F9", &[], &["EXCEL.EXE"])];
        assert_eq!(find_trigger_conflict(&list, 1), Some(0));
        // 両方すべてのアプリなら、除くアプリがあっても重なる
        let list = [with_apps("F9", &[], &["excel"]), with_apps("F9", &[], &["winword"])];
        assert_eq!(find_trigger_conflict(&list, 0), Some(1));
        // 止めてある・読めない割り当ては相手にしない
        let mut off = with_apps("F9", &[], &[]);
        off.enabled = false;
        let list = [with_apps("F9", &[], &[]), off, setting("F9", "fly", "")];
        assert_eq!(find_trigger_conflict(&list, 0), None);
        // 止めてある割り当て自身は調べられる
        assert_eq!(find_trigger_conflict(&list, 1), Some(0));
        // 左右・文字の入力
        let list = [with_apps("LCtrl+A", &[], &[]), with_apps("RCtrl+A", &[], &[]), with_apps("Ctrl+A", &[], &[])];
        assert_eq!(find_trigger_conflict(&list, 0), Some(2));
        assert_eq!(find_trigger_conflict(&list, 1), Some(2));
        let list = [with_apps("Typed:btw", &[], &[]), with_apps("TypedEnd:xbtw", &[], &[])];
        assert_eq!(find_trigger_conflict(&list, 1), Some(0));
    }

    #[test]
    fn conflicts_with_remap_and_new_triggers() {
        let remap = Hotkey::parse("Ctrl+B").unwrap();
        let excel = vec!["EXCEL.EXE".to_string()];
        // 左右を指定しても、値貼り付けと重なる
        assert!(find_conflict(&[setting("RCtrl+B", "block", "")], (remap, &excel)).is_some());
        // Excel を除いていれば重ならない
        let mut s = setting("Ctrl+B", "block", "");
        s.exclude_apps = vec!["excel".into()];
        assert!(find_conflict(&[s], (remap, &excel)).is_none());
        // キー以外のきっかけ同士
        let msg = find_conflict(
            &[setting("MouseX1", "block", ""), setting("MouseX1", "paste_plain", "")],
            (remap, &excel),
        )
        .unwrap();
        assert!(msg.contains("1 番目と 2 番目") && msg.contains("同じきっかけ（MouseX1）"), "{msg}");
        // 左と右は重ならない
        assert!(find_conflict(
            &[setting("LCtrl+Q", "block", ""), setting("RCtrl+Q", "paste_plain", "")],
            (remap, &excel)
        )
        .is_none());
        // 値貼り付けのキーを使っている割り当ての番号（キーのきっかけだけ）
        assert_eq!(
            find_key_in_rules(&[setting("MouseX1", "block", ""), setting("RCtrl+B", "block", "")], remap),
            Some(2)
        );
    }

    #[test]
    fn old_settings_still_work() {
        // 以前の settings.json の割り当て（新しい欄なし）がそのまま読めて、同じ意味になる
        let rules: Vec<HotkeyRuleSetting> = serde_json::from_str(
            r#"[
                { "hotkey": "Ctrl+Alt+V", "action": "paste_plain" },
                { "hotkey": "F9", "action": "send_keys", "value": "Ctrl+Alt+V, V, Enter", "apps": ["excel"] },
                { "hotkey": "Win+N", "action": "run", "value": "notepad.exe", "args": "a.txt" },
                { "hotkey": "Ctrl+Alt+D", "action": "type_text", "value": "{date}", "input": "keys" }
            ]"#,
        )
        .unwrap();
        let (compiled, problems) = compile(&rules);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(compiled.len(), 4);
        assert_eq!(compiled[0].hotkey(), Hotkey::parse("Ctrl+Alt+V").unwrap());
        assert_eq!(
            compiled[0].trigger,
            Trigger::Key {
                hotkey: Hotkey::parse("Ctrl+Alt+V").unwrap(),
                sides: ModSides::ANY
            }
        );
        assert_eq!(compiled[1].apps, ["EXCEL.EXE"]);
        assert!(compiled[1].exclude_apps.is_empty());
        assert_eq!(compiled[2].hotkey().format(), "Win+N");
        assert_eq!(
            compiled[3].action,
            Action::TypeText {
                text: "{date}".into(),
                paste: false
            }
        );
        assert_eq!(describe(&rules[1]), "F9 → キーを送る「Ctrl+Alt+V, V, Enter」（EXCEL.EXE）");
    }

    #[test]
    fn first_overlap_skips_disabled() {
        let mut rules = vec![
            setting("F9", "block", ""),
            setting("Ctrl+Q", "block", ""),
            setting("Ctrl+Q", "paste_plain", ""),
        ];
        assert_eq!(first_overlap(&rules), Some((1, 2)));
        rules[1].enabled = false;
        assert_eq!(first_overlap(&rules), None);
        assert_eq!(first_overlap(&[]), None);
    }
}
