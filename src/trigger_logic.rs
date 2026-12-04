//! キー割り当てのきっかけを捕まえるための判断ロジック（キーボード・マウスのフックが使う）。
//!
//! - [`RuleTable`] … 割り当てを、フックで素早く引けるよう、キーやボタンごとに分けた表。
//! - [`HeldMods`] と [`mods_match`] … 押されている修飾キー（左右別）と、きっかけとの比べ方。
//! - [`AloneTracker`] … 修飾キーだけを押して離したか。
//! - [`RemapTracker`] と [`remap_events`] … キーの置き換えで、押したものを確実に離すための覚え。
//! - [`CaptureMachine`] … キー割り当て画面の入力待ち受け（押された操作から、きっかけを決める）。
//! - [`KeySet`] と [`SwallowedKeys`] … 押下を握りつぶしたキーの、繰り返しと「離した」も握りつぶすための覚え。
//! - [`WheelAccumulator`] … ホイールを回した量を足して、1 段ごとに数える。
//!
//! Win32 API に触れないので、Linux 上でもテストを実行して確かめられる。
//! 時刻はすべてミリ秒（Windows の `GetTickCount` やフックの時刻。一周するので差で比べる）。

use crate::clip_history::Modifier;
use crate::hotkey_rules::{Action, ModSides, MouseButtonTrigger, Rule, Side, Trigger};
use crate::macros::MouseButton;
use crate::remap_logic::{self, Hotkey};

/// [`HeldMods::ours`] などに使う、修飾キーの種類のビット（[`crate::keyboard`] と同じ値）。
pub const MOD_CTRL: u32 = 1;
pub const MOD_SHIFT: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_WIN: u32 = 8;

/// 修飾キーの仮想キーコードを、修飾キーの種類のビットにする。修飾キーでなければ 0。
pub fn modifier_kind_bit(vk: u32) -> u32 {
    match vk {
        0x11 | 0xA2 | 0xA3 => MOD_CTRL,
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT,
        0x12 | 0xA4 | 0xA5 => MOD_ALT,
        0x5B | 0x5C => MOD_WIN,
        _ => 0,
    }
}

/// 修飾キーだけのきっかけの仮想キーコード（`rule_vk`。`0x11` などは左右どちらでも）に、
/// 押された修飾キー（`vk`。フックには左右を分けたものが届く）が当てはまるか。
pub fn modifier_vk_matches(rule_vk: u32, vk: u32) -> bool {
    match rule_vk {
        0x10..=0x12 => modifier_kind_bit(rule_vk) == modifier_kind_bit(vk),
        other => other == vk,
    }
}

// --- 押されている修飾キー ---

/// 押されている修飾キー（左右別）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldMods {
    pub lctrl: bool,
    pub rctrl: bool,
    pub lshift: bool,
    pub rshift: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub lwin: bool,
    pub rwin: bool,
}

impl HeldMods {
    /// 左右の修飾キーの仮想キーコードそれぞれについて、押されているかを `is_down` で調べて作る。
    pub fn read(is_down: impl Fn(u32) -> bool) -> HeldMods {
        HeldMods {
            lctrl: is_down(0xA2),
            rctrl: is_down(0xA3),
            lshift: is_down(0xA0),
            rshift: is_down(0xA1),
            lalt: is_down(0xA4),
            ralt: is_down(0xA5),
            lwin: is_down(0x5B),
            rwin: is_down(0x5C),
        }
    }

    /// 修飾キーが押された・離された。左右を区別しない仮想キーコード（`0x11` など）は左として扱う。
    pub fn set(&mut self, vk: u32, down: bool) {
        let slot = match vk {
            0x11 | 0xA2 => &mut self.lctrl,
            0xA3 => &mut self.rctrl,
            0x10 | 0xA0 => &mut self.lshift,
            0xA1 => &mut self.rshift,
            0x12 | 0xA4 => &mut self.lalt,
            0xA5 => &mut self.ralt,
            0x5B => &mut self.lwin,
            0x5C => &mut self.rwin,
            _ => return,
        };
        *slot = down;
    }

    /// その修飾キー（左右を区別しないものは左）が押されているか。
    fn get(&self, vk: u32) -> bool {
        let mut copy = *self;
        let before = copy;
        copy.set(vk, false);
        copy != before
    }

    /// どれかの修飾キーが押されているか。
    pub fn any(&self) -> bool {
        self.flags().has_modifiers()
    }

    /// 押されている修飾キーの印（`vk` は 0）。
    pub fn flags(&self) -> Hotkey {
        Hotkey {
            ctrl: self.lctrl || self.rctrl,
            shift: self.lshift || self.rshift,
            alt: self.lalt || self.ralt,
            win: self.lwin || self.rwin,
            vk: 0,
        }
    }

    /// 押されている修飾キーの左右（片側だけなら、その側。両方か、押していなければどちらでも）。
    pub fn sides(&self) -> ModSides {
        let side = |left: bool, right: bool| match (left, right) {
            (true, false) => Side::Left,
            (false, true) => Side::Right,
            _ => Side::Any,
        };
        ModSides {
            ctrl: side(self.lctrl, self.rctrl),
            shift: side(self.lshift, self.rshift),
            alt: side(self.lalt, self.ralt),
            win: side(self.lwin, self.rwin),
        }
    }
}

/// 1 つの修飾キーが、きっかけの指定と合うか。`ours` は、アプリが「離した」を送ったが利用者は
/// まだ押しているはずのもの（左右は分からないので、どちらの側の指定にも合うとみなす）。
fn side_matches(left: bool, right: bool, ours: bool, want: bool, side: Side) -> bool {
    if !want {
        return !(left || right || ours);
    }
    match side {
        Side::Any => left || right || ours,
        Side::Left => left || (ours && !right),
        Side::Right => right || (ours && !left),
    }
}

/// 押されている修飾キー（`held`。`ours` は [`MOD_CTRL`] などのビット）が、きっかけの修飾キー
/// （`hotkey` の印と `sides` の左右）とちょうど一致するか。含まない修飾キーは押されていないこと。
pub fn mods_match(held: &HeldMods, ours: u32, hotkey: &Hotkey, sides: &ModSides) -> bool {
    side_matches(held.lctrl, held.rctrl, ours & MOD_CTRL != 0, hotkey.ctrl, sides.ctrl)
        && side_matches(held.lshift, held.rshift, ours & MOD_SHIFT != 0, hotkey.shift, sides.shift)
        && side_matches(held.lalt, held.ralt, ours & MOD_ALT != 0, hotkey.alt, sides.alt)
        && side_matches(held.lwin, held.rwin, ours & MOD_WIN != 0, hotkey.win, sides.win)
}

// --- 割り当ての表 ---

/// [`Modifier`] の並びの位置（[`RuleTable`] の 2 回押しの表に使う）。
pub fn double_index(key: Modifier) -> usize {
    match key {
        Modifier::Ctrl => 0,
        Modifier::Shift => 1,
        Modifier::Alt => 2,
    }
}

/// [`MouseButtonTrigger`] の並びの位置。
fn mouse_index(button: MouseButtonTrigger) -> usize {
    match button {
        MouseButtonTrigger::Middle => 0,
        MouseButtonTrigger::X1 => 1,
        MouseButtonTrigger::X2 => 2,
        MouseButtonTrigger::WheelUp => 3,
        MouseButtonTrigger::WheelDown => 4,
    }
}

/// 割り当てを、きっかけの種類とキー（ボタン）ごとに分けた表。中身は割り当ての位置で、
/// 割り当ての順（上から順）に並ぶ。
#[derive(Debug, Default)]
pub struct RuleTable {
    /// キーのきっかけ（置き換えを含む）。仮想キーコード（[`remap_logic::canonical_vk`] で
    /// そろえたもの）ごと。
    keys: Vec<Vec<usize>>,
    /// 修飾キーだけのきっかけ（置き換えを含む）。
    alone: Vec<usize>,
    /// 2 回押し（[`double_index`] の順）。
    double: [Vec<usize>; 3],
    /// マウス（[`MouseButtonTrigger::ALL`] の順）。
    mouse: [Vec<usize>; 5],
    /// 文字の入力のきっかけ（文字, 区切りのキーで決めるか）と、その割り当ての位置。
    typed: Vec<(String, bool)>,
    typed_rules: Vec<usize>,
}

impl RuleTable {
    pub fn build(rules: &[Rule]) -> RuleTable {
        let mut table = RuleTable {
            keys: vec![Vec::new(); 256],
            ..RuleTable::default()
        };
        for (index, rule) in rules.iter().enumerate() {
            match &rule.trigger {
                Trigger::Key { hotkey, .. } => {
                    let vk = remap_logic::canonical_vk(hotkey.vk);
                    if let Some(list) = table.keys.get_mut(vk as usize) {
                        list.push(index);
                    }
                }
                Trigger::ModifierAlone { .. } => table.alone.push(index),
                Trigger::Double(key) => table.double[double_index(*key)].push(index),
                Trigger::Mouse { button, .. } => table.mouse[mouse_index(*button)].push(index),
                Trigger::Typed { text, on_terminator } => {
                    table.typed.push((text.clone(), *on_terminator));
                    table.typed_rules.push(index);
                }
            }
        }
        table
    }

    /// そのキー（そろえた仮想キーコード）をきっかけにする割り当て。
    pub fn keys(&self, vk: u32) -> &[usize] {
        self.keys.get(vk as usize).map_or(&[], Vec::as_slice)
    }

    /// 修飾キーだけをきっかけにする割り当て。
    pub fn alone(&self) -> &[usize] {
        &self.alone
    }

    /// その修飾キーの 2 回押しをきっかけにする割り当て。
    pub fn double(&self, key: Modifier) -> &[usize] {
        &self.double[double_index(key)]
    }

    /// そのマウスの操作をきっかけにする割り当て。
    pub fn mouse(&self, button: MouseButtonTrigger) -> &[usize] {
        &self.mouse[mouse_index(button)]
    }

    /// 文字の入力のきっかけ（[`crate::typed_buffer::TypedBuffer::matches`] に渡す）。
    pub fn typed(&self) -> &[(String, bool)] {
        &self.typed
    }

    /// [`RuleTable::typed`] の位置から、割り当ての位置を引く。
    pub fn typed_rule(&self, entry: usize) -> usize {
        self.typed_rules[entry]
    }

    /// 区切りのキーで決める（`TypedEnd:`）きっかけがあるか。
    pub fn has_typed_end(&self) -> bool {
        self.typed.iter().any(|(_, end)| *end)
    }
}

/// 割り当てが「キーを別のキーに置き換える」なら、置き換え先。
pub fn remap_target(rule: &Rule) -> Option<Hotkey> {
    match rule.action {
        Action::RemapKey { to } => Some(to),
        _ => None,
    }
}

// --- 修飾キーだけ ---

/// 修飾キーを、ほかのキーやマウスのボタンを押さずに押して離したかを見る。
#[derive(Debug, Default)]
pub struct AloneTracker {
    /// 押している修飾キー（[`modifier_slot`] のビット）。押しっぱなしの繰り返しを見分ける。
    held: u8,
    /// 単独で押されている最中の修飾キー。
    pending: Option<u32>,
}

/// 修飾キーの仮想キーコードを、左右別のビットにする（左右を区別しないものは左）。
fn modifier_slot(vk: u32) -> u8 {
    match vk {
        0x11 | 0xA2 => 1,
        0xA3 => 2,
        0x10 | 0xA0 => 4,
        0xA1 => 8,
        0x12 | 0xA4 => 16,
        0xA5 => 32,
        0x5B => 64,
        0x5C => 128,
        _ => 0,
    }
}

impl AloneTracker {
    /// 数え直す（マウスのボタンを押したときなど）。押している修飾キーの覚えは残す。
    pub fn reset(&mut self) {
        self.pending = None;
    }

    /// キーが押された・離された。`others_down` は、このキーのほかに修飾キーが押されているか
    /// （押したときだけ使う）。修飾キーが単独で押されて離されたら、その仮想キーコードを返す。
    ///
    /// ほかの修飾キーが押されているかは `others_down` だけで決める。押している修飾キーの覚え
    /// （`held`）は繰り返しを見分けるためだけに使う。「離した」がフックに届かなかった（記録の最中や、
    /// 管理者として動くアプリの上で離した）ときに、残った覚えで単独のきっかけが効かなくならない
    /// よう、ほかに押されていないときは、ほかの修飾キーの覚えを捨てる。
    pub fn on_key(&mut self, vk: u32, down: bool, others_down: bool) -> Option<u32> {
        let slot = modifier_slot(vk);
        if slot == 0 {
            if down {
                self.pending = None;
            }
            return None;
        }
        if down {
            if self.held & slot != 0 {
                // 押しっぱなしの繰り返し。
                if !others_down {
                    self.held = slot;
                }
                return None;
            }
            if others_down {
                self.held |= slot;
                self.pending = None;
            } else {
                self.held = slot;
                self.pending = Some(vk);
            }
            return None;
        }
        self.held &= !slot;
        if self.pending == Some(vk) {
            self.pending = None;
            return Some(vk);
        }
        None
    }
}

// --- キーの置き換え ---

/// キーの置き換えで送る、押す・離すの並び（最大で修飾キー 4 つとキー 1 つ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeySeq {
    items: [(u32, bool); 5],
    len: usize,
}

impl KeySeq {
    fn push(&mut self, vk: u32, up: bool) {
        if self.len < self.items.len() {
            self.items[self.len] = (vk, up);
            self.len += 1;
        }
    }

    /// （仮想キーコード, 離すなら真）の並び。
    pub fn as_slice(&self) -> &[(u32, bool)] {
        &self.items[..self.len]
    }
}

/// 置き換えたキーの、どの時点か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemapPhase {
    /// 押した。修飾キーを押してから、キーを押す。
    Down,
    /// 押しっぱなし（オートリピート）。キーだけをもう一度押す。
    Repeat,
    /// 離した。キーを離してから、修飾キーを逆の順に離す。
    Up,
}

/// 置き換え先 `to` を、押す・離すの並びにする。
pub fn remap_events(to: &Hotkey, phase: RemapPhase) -> KeySeq {
    let mods: [(bool, u32); 4] = [(to.ctrl, 0x11), (to.shift, 0x10), (to.alt, 0x12), (to.win, 0x5B)];
    let mut seq = KeySeq::default();
    match phase {
        RemapPhase::Down => {
            for (on, vk) in mods {
                if on && vk != to.vk {
                    seq.push(vk, false);
                }
            }
            seq.push(to.vk, false);
        }
        RemapPhase::Repeat => seq.push(to.vk, false),
        RemapPhase::Up => {
            seq.push(to.vk, true);
            for (on, vk) in mods.into_iter().rev() {
                if on && vk != to.vk {
                    seq.push(vk, true);
                }
            }
        }
    }
    seq
}

/// 押しっぱなしのキーの「離した」を見逃した（管理者として動くアプリの上で離されたなど）と
/// みなすまでの時間。押しっぱなしの間はオートリピートが届き続ける。
pub const REMAP_STALE_MS: u32 = 1500;

/// 置き換え中のキー（押したキーと、代わりに押したもの）。割り当てや前面のアプリが途中で
/// 変わっても、離したときに、押したときに押したものを離せるように覚えておく。
#[derive(Debug, Default)]
pub struct RemapTracker {
    /// （押したキー, 置き換え先, 最後に届いた時刻）
    active: Vec<(u32, Hotkey, u32)>,
}

impl RemapTracker {
    /// 押したキー `vk` がすでに置き換え中なら、繰り返しとして置き換え先を返す（時刻を更新する）。
    /// 最後に届いてから [`REMAP_STALE_MS`] を過ぎていたら、離したのを見逃したとみなして、
    /// 置き換え先を返して覚えを消す（呼ぶ側は、それを離してから新しく押したものとして扱う）。
    pub fn repeat(&mut self, vk: u32, time: u32) -> Option<(Hotkey, RemapPhase)> {
        let position = self.active.iter().position(|(v, _, _)| *v == vk)?;
        let (_, to, last) = self.active[position];
        if time.wrapping_sub(last) > REMAP_STALE_MS {
            self.active.swap_remove(position);
            return Some((to, RemapPhase::Up));
        }
        self.active[position].2 = time;
        Some((to, RemapPhase::Repeat))
    }

    /// 置き換えを始める（押したキー `vk` を `to` に置き換えて押した）。
    pub fn start(&mut self, vk: u32, to: Hotkey, time: u32) {
        self.active.retain(|(v, _, _)| *v != vk);
        self.active.push((vk, to, time));
    }

    /// 押したキー `vk` が離された。置き換え中なら、離すべき置き換え先を返す。
    pub fn release(&mut self, vk: u32) -> Option<Hotkey> {
        let position = self.active.iter().position(|(v, _, _)| *v == vk)?;
        Some(self.active.swap_remove(position).1)
    }
}

// --- 握りつぶしたキーの「離した」 ---

/// 仮想キーコード（0〜255）の集まり。押下を握りつぶしたキーの「離した」も握りつぶすために使う。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeySet([u64; 4]);

impl KeySet {
    pub fn insert(&mut self, vk: u32) {
        let vk = (vk & 0xFF) as usize;
        self.0[vk / 64] |= 1 << (vk % 64);
    }

    /// 含んでいるか。
    pub fn contains(&self, vk: u32) -> bool {
        let vk = (vk & 0xFF) as usize;
        self.0[vk / 64] & (1u64 << (vk % 64)) != 0
    }

    /// 含んでいれば取り除いて真を返す。
    pub fn take(&mut self, vk: u32) -> bool {
        let had = self.contains(vk);
        let vk = (vk & 0xFF) as usize;
        self.0[vk / 64] &= !(1u64 << (vk % 64));
        had
    }
}

/// 押しても「離した」が届かないキー（日本語配列の英数・カタカナ・ひらがな・半角/全角・ローマ字など。
/// `0xF0`〜`0xF6`）。押下を握りつぶしても、対応する「離した」を待ってはいけない。
pub fn no_key_up(vk: u32) -> bool {
    matches!(vk, 0xF0..=0xF6)
}

/// 握りつぶしたキーの押下が、離されたのを見逃した（管理者として動くアプリの上で離したなど）と
/// みなすまでの時間。押しっぱなしの間はオートリピートが届き続ける。
pub const SWALLOW_STALE_MS: u32 = 1500;

/// 押下を握りつぶしたキー。離すまでの押しっぱなしの繰り返しと、「離した」も握りつぶす
/// （繰り返しを通すと、アプリからは押されたままに見える。特に修飾キーは、押されたままになる）。
#[derive(Debug, Clone)]
pub struct SwallowedKeys {
    keys: KeySet,
    /// キーごとの、最後に届いた時刻。
    times: [u32; 256],
}

impl Default for SwallowedKeys {
    fn default() -> Self {
        SwallowedKeys {
            keys: KeySet::default(),
            times: [0; 256],
        }
    }
}

impl SwallowedKeys {
    /// 押下を握りつぶした（`time` はその時刻）。「離した」が届かないキー（[`no_key_up`]）は覚えない
    /// （覚えると、次に押したときに繰り返しとみなしてしまう）。
    pub fn insert(&mut self, vk: u32, time: u32) {
        if no_key_up(vk) {
            return;
        }
        self.keys.insert(vk);
        self.times[(vk & 0xFF) as usize] = time;
    }

    /// 押された。握りつぶしたキーの押しっぱなしの繰り返しなら、真を返す（時刻を更新する）。
    /// 最後に届いてから [`SWALLOW_STALE_MS`] を過ぎていたら、離したのを見逃したとみなして忘れる
    /// （偽を返す）。
    pub fn repeat(&mut self, vk: u32, time: u32) -> bool {
        if !self.keys.contains(vk) {
            return false;
        }
        let slot = &mut self.times[(vk & 0xFF) as usize];
        if time.wrapping_sub(*slot) > SWALLOW_STALE_MS {
            self.keys.take(vk);
            return false;
        }
        *slot = time;
        true
    }

    /// 離された。握りつぶしたキーなら取り除いて真を返す。
    pub fn take(&mut self, vk: u32) -> bool {
        self.keys.take(vk)
    }
}

// --- マウス ---

/// フックに届いたマウスの出来事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEvent {
    Button { button: MouseButton, down: bool },
    /// ホイール（`up` は奥へ回した）。
    Wheel { up: bool },
}

/// マウスのフックのメッセージ（`WM_LBUTTONDOWN` など）と `mouseData` から、出来事を読む。
/// ボタンとホイール以外（動かしただけなど）は `None`。
pub fn mouse_event(message: u32, mouse_data: u32) -> Option<MouseEvent> {
    let high = (mouse_data >> 16) as u16;
    let button = |button, down| Some(MouseEvent::Button { button, down });
    match message {
        0x0201 => button(MouseButton::Left, true),
        0x0202 => button(MouseButton::Left, false),
        0x0204 => button(MouseButton::Right, true),
        0x0205 => button(MouseButton::Right, false),
        0x0207 => button(MouseButton::Middle, true),
        0x0208 => button(MouseButton::Middle, false),
        0x020B | 0x020C => {
            let which = match high {
                1 => MouseButton::X1,
                2 => MouseButton::X2,
                _ => return None,
            };
            button(which, message == 0x020B)
        }
        0x020A => {
            let delta = high as i16;
            (delta != 0).then_some(MouseEvent::Wheel { up: delta > 0 })
        }
        _ => None,
    }
}

/// ホイールを回した量（`mouseData` の上位ワード。奥へ回すと正。1 段は 120）。
pub fn wheel_delta(mouse_data: u32) -> i32 {
    i32::from((mouse_data >> 16) as u16 as i16)
}

/// ホイールの 1 段の量（`WHEEL_DELTA`）。
pub const WHEEL_NOTCH: i32 = 120;
/// これだけ回さなかったら、足した量を捨てる。
pub const WHEEL_RESET_MS: u32 = 500;

/// ホイールを回した量を足して、1 段（[`WHEEL_NOTCH`]）に達するごとに数える。高分解能のホイールや
/// タッチパッドは、1 段より小さい量を何度も送るので、1 回の出来事ごとに数えると多すぎる。
/// 向きが変わったときと、[`WHEEL_RESET_MS`] 回さなかったときは、足した量を捨てる。
#[derive(Debug, Default)]
pub struct WheelAccumulator {
    sum: i32,
    last: u32,
}

impl WheelAccumulator {
    /// 回した（`delta` は量、`time` は時刻）。1 段に達したら真（余りは次へ持ち越す）。
    pub fn feed(&mut self, delta: i32, time: u32) -> bool {
        if delta == 0 {
            return false;
        }
        if self.sum != 0
            && ((self.sum > 0) != (delta > 0) || time.wrapping_sub(self.last) > WHEEL_RESET_MS)
        {
            self.sum = 0;
        }
        self.last = time;
        self.sum = self.sum.saturating_add(delta);
        if self.sum.abs() >= WHEEL_NOTCH {
            self.sum %= WHEEL_NOTCH;
            return true;
        }
        false
    }
}

/// きっかけにできるボタンなら、そのきっかけ（中央・横のボタン）。
pub fn trigger_button(button: MouseButton) -> Option<MouseButtonTrigger> {
    match button {
        MouseButton::Middle => Some(MouseButtonTrigger::Middle),
        MouseButton::X1 => Some(MouseButtonTrigger::X1),
        MouseButton::X2 => Some(MouseButtonTrigger::X2),
        MouseButton::Left | MouseButton::Right => None,
    }
}

/// ボタンの [`KeySet`] での番号（キーの仮想キーコードとは別の集まりに入れる）。
pub fn button_slot(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::X1 => 3,
        MouseButton::X2 => 4,
    }
}

// --- 入力待ち受け ---

/// 修飾キーを単独で押して離してから、これだけの間に同じ修飾キーをもう一度押したら 2 回押し。
pub const CAPTURE_DOUBLE_MS: u32 = 450;
/// 入力待ち受けを、これだけ何も決まらなければ取りやめる。
pub const CAPTURE_TIMEOUT_MS: u32 = 15_000;

/// 入力待ち受けに届く出来事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureInput {
    /// キー（利用者が押したもの。左右を分けた仮想キーコード）。
    Key { vk: u32, down: bool },
    /// マウスの中央・横のボタンを押した、またはホイールを回した。
    Mouse(MouseButtonTrigger),
    /// 時間が過ぎた（何も押されていないときに、時間切れを確かめる）。
    Tick,
}

/// 入力待ち受けの様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureStatus {
    /// まだ決まっていない。
    Waiting,
    /// 終わった（取りやめたら `None`）。
    Finished(Option<Trigger>),
}

/// 入力待ち受け。押された操作を順に受け取り、きっかけが決まったら [`CaptureStatus::Finished`]。
///
/// - 修飾キー（いくつでも）を押しながらキーを押す → キーのきっかけ（キーを押した時点で決まる）。
/// - 修飾キーを押しながら（押さなくても）マウスのボタン・ホイール → マウスのきっかけ。
/// - 修飾キーを 1 つだけ押して離す → [`CAPTURE_DOUBLE_MS`] のあいだに同じ修飾キーをもう一度
///   押せば 2 回押し（Ctrl・Shift・Alt だけ）、押さなければ修飾キーだけのきっかけ。
/// - 修飾キーなしの `Esc` で取りやめ。[`CAPTURE_TIMEOUT_MS`] 決まらなければ取りやめ。
///
/// `distinguish_sides` が真なら、押した修飾キーの左右をそのまま書く（`RCtrl+A`・`LShift`）。
/// 偽なら左右を区別しない（`Ctrl+A`・`Shift`）。Win だけは左右を区別しない書き方が無いので、
/// 修飾キーだけのきっかけでは常に押した側（`LWin`・`RWin`）にする。
#[derive(Debug)]
pub struct CaptureMachine {
    distinguish_sides: bool,
    started: u32,
    held: HeldMods,
    /// 何も押していない状態から押した修飾キー（ほかを押すまで、単独の候補）。
    candidate: Option<u32>,
    /// 単独で押して離した修飾キーと、離した時刻（2 回押しを待っている）。
    lone: Option<(u32, u32)>,
}

impl CaptureMachine {
    pub fn new(distinguish_sides: bool, now: u32) -> CaptureMachine {
        CaptureMachine {
            distinguish_sides,
            started: now,
            held: HeldMods::default(),
            candidate: None,
            lone: None,
        }
    }

    /// 待ち受けを始める前から押されていた修飾キーを知らせる（その修飾キーを押しながらキーを
    /// 押せば、修飾キーつきのきっかけになる）。
    pub fn seed_held(&mut self, held: HeldMods) {
        self.held = held;
    }

    /// 単独で押して離した修飾キーのきっかけ。
    fn alone_trigger(&self, vk: u32) -> Trigger {
        let vk = if self.distinguish_sides || modifier_kind_bit(vk) == MOD_WIN {
            match vk {
                0x11 => 0xA2,
                0x10 => 0xA0,
                0x12 => 0xA4,
                other => other,
            }
        } else {
            match modifier_kind_bit(vk) {
                MOD_CTRL => 0x11,
                MOD_SHIFT => 0x10,
                _ => 0x12,
            }
        };
        Trigger::ModifierAlone { vk }
    }

    /// 押している修飾キーの左右（区別しないなら、すべてどちらでも）。
    fn sides(&self) -> ModSides {
        if self.distinguish_sides {
            self.held.sides()
        } else {
            ModSides::ANY
        }
    }

    /// 出来事を 1 つ受け取る（`now` は今の時刻）。
    pub fn feed(&mut self, input: CaptureInput, now: u32) -> CaptureStatus {
        // 2 回目を待つ時間が過ぎていれば、修飾キーだけのきっかけで決まり。
        if let Some((vk, released)) = self.lone {
            if now.wrapping_sub(released) > CAPTURE_DOUBLE_MS {
                return CaptureStatus::Finished(Some(self.alone_trigger(vk)));
            }
        }
        if now.wrapping_sub(self.started) > CAPTURE_TIMEOUT_MS {
            return CaptureStatus::Finished(None);
        }
        match input {
            CaptureInput::Tick => CaptureStatus::Waiting,
            CaptureInput::Mouse(button) => CaptureStatus::Finished(Some(Trigger::Mouse {
                button,
                hotkey: self.held.flags(),
                sides: self.sides(),
            })),
            CaptureInput::Key { vk, down } => {
                let vk = remap_logic::canonical_vk(vk);
                let kind = modifier_kind_bit(vk);
                if kind != 0 {
                    self.on_modifier(vk, kind, down, now)
                } else if !down {
                    CaptureStatus::Waiting
                } else if vk == 0x1B && !self.held.any() {
                    CaptureStatus::Finished(None)
                } else if remap_logic::key_name(vk).is_some() {
                    CaptureStatus::Finished(Some(Trigger::Key {
                        hotkey: Hotkey { vk, ..self.held.flags() },
                        sides: self.sides(),
                    }))
                } else {
                    // 表に無いキーは使えないので、見なかったことにする。
                    CaptureStatus::Waiting
                }
            }
        }
    }

    fn on_modifier(&mut self, vk: u32, kind: u32, down: bool, now: u32) -> CaptureStatus {
        let was_down = self.held.get(vk);
        if down {
            if was_down {
                return CaptureStatus::Waiting;
            }
            if let Some((lone_vk, _)) = self.lone.take() {
                if modifier_kind_bit(lone_vk) == kind {
                    let double = match kind {
                        MOD_CTRL => Some(Modifier::Ctrl),
                        MOD_SHIFT => Some(Modifier::Shift),
                        MOD_ALT => Some(Modifier::Alt),
                        _ => None,
                    };
                    return CaptureStatus::Finished(Some(match double {
                        Some(key) => Trigger::Double(key),
                        // Win には 2 回押しが無いので、1 回目の単独で決める。
                        None => self.alone_trigger(lone_vk),
                    }));
                }
                // 別の修飾キーを押した。1 回目は取り消して、新しく数える。
            }
            self.candidate = (!self.held.any()).then_some(vk);
            self.held.set(vk, true);
            return CaptureStatus::Waiting;
        }
        self.held.set(vk, false);
        if self.candidate == Some(vk) && !self.held.any() {
            self.candidate = None;
            self.lone = Some((vk, now));
        } else if self.candidate == Some(vk) {
            self.candidate = None;
        }
        CaptureStatus::Waiting
    }

    /// 修飾キーを押しているか（入力待ち受けの間は、キーを握りつぶすので Windows のキーの状態に
    /// 表れない。修飾キーつきのホイールを捕まえるかどうかに使う）。
    pub fn holding_modifier(&self) -> bool {
        self.held.any()
    }

    /// 単独の修飾キーの 2 回目を待っているか（待っている間は、時間で決まる）。
    #[cfg(test)]
    fn waiting_second_tap(&self) -> bool {
        self.lone.is_some()
    }
}

/// 割り当てが「キーを別のキーに置き換える」か（置き換えは、修飾キーの状態にかかわらず効く）。
pub fn is_remap(rule: &Rule) -> bool {
    matches!(rule.action, Action::RemapKey { .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hk(text: &str) -> Hotkey {
        Hotkey::parse(text).unwrap()
    }

    fn key_trigger(text: &str) -> (Hotkey, ModSides) {
        match Trigger::parse(text).unwrap() {
            Trigger::Key { hotkey, sides } => (hotkey, sides),
            other => panic!("{other:?}"),
        }
    }

    fn held(vks: &[u32]) -> HeldMods {
        let mut h = HeldMods::default();
        for vk in vks {
            h.set(*vk, true);
        }
        h
    }

    #[test]
    fn side_specific_modifiers() {
        let (lctrl_a, lsides) = key_trigger("LCtrl+A");
        let (ctrl_a, any) = key_trigger("Ctrl+A");
        assert!(mods_match(&held(&[0xA2]), 0, &lctrl_a, &lsides));
        assert!(!mods_match(&held(&[0xA3]), 0, &lctrl_a, &lsides));
        assert!(mods_match(&held(&[0xA3]), 0, &ctrl_a, &any));
        assert!(mods_match(&held(&[0xA2]), 0, &ctrl_a, &any));
        // 両方押していれば、左の指定にも合う。
        assert!(mods_match(&held(&[0xA2, 0xA3]), 0, &lctrl_a, &lsides));
        // ほかの修飾キーを押していれば合わない（ちょうど一致）。
        assert!(!mods_match(&held(&[0xA2, 0xA0]), 0, &ctrl_a, &any));
        assert!(!mods_match(&held(&[]), 0, &ctrl_a, &any));
        let (rshift_alt_x, sides) = key_trigger("RShift+Alt+X");
        assert!(mods_match(&held(&[0xA1, 0xA5]), 0, &rshift_alt_x, &sides));
        assert!(!mods_match(&held(&[0xA0, 0xA5]), 0, &rshift_alt_x, &sides));
    }

    #[test]
    fn bare_key_requires_no_modifiers() {
        let (f13, sides) = key_trigger("F13");
        assert!(mods_match(&held(&[]), 0, &f13, &sides));
        assert!(!mods_match(&held(&[0xA0]), 0, &f13, &sides));
        assert!(!mods_match(&held(&[0x5C]), 0, &f13, &sides));
    }

    #[test]
    fn released_by_us_counts_as_held() {
        let (ctrl_a, any) = key_trigger("Ctrl+A");
        let (rctrl_a, rsides) = key_trigger("RCtrl+A");
        assert!(mods_match(&held(&[]), MOD_CTRL, &ctrl_a, &any));
        assert!(mods_match(&held(&[]), MOD_CTRL, &rctrl_a, &rsides));
        // 左を押しているのが分かっているなら、右の指定には合わない。
        assert!(!mods_match(&held(&[0xA2]), MOD_CTRL, &rctrl_a, &rsides));
        let (f13, sides) = key_trigger("F13");
        assert!(!mods_match(&held(&[]), MOD_ALT, &f13, &sides));
    }

    #[test]
    fn modifier_vk_matching() {
        assert!(modifier_vk_matches(0x11, 0xA2));
        assert!(modifier_vk_matches(0x11, 0xA3));
        assert!(!modifier_vk_matches(0x11, 0xA0));
        assert!(modifier_vk_matches(0xA3, 0xA3));
        assert!(!modifier_vk_matches(0xA3, 0xA2));
        assert!(modifier_vk_matches(0x5C, 0x5C));
        assert!(!modifier_vk_matches(0x5B, 0x5C));
        assert!(modifier_vk_matches(0x12, 0xA5));
    }

    #[test]
    fn alone_fires_on_clean_release() {
        let mut t = AloneTracker::default();
        assert_eq!(t.on_key(0xA3, true, false), None);
        assert_eq!(t.on_key(0xA3, true, false), None); // 繰り返し
        assert_eq!(t.on_key(0xA3, false, false), Some(0xA3));
        // もう一度離しても出ない。
        assert_eq!(t.on_key(0xA3, false, false), None);
    }

    #[test]
    fn alone_cancelled_by_other_key_or_mouse() {
        let mut t = AloneTracker::default();
        t.on_key(0xA2, true, false);
        t.on_key(0x41, true, false);
        t.on_key(0x41, false, false);
        assert_eq!(t.on_key(0xA2, false, false), None);
        // 押しっぱなしの繰り返しで、候補に戻らない。
        t.on_key(0xA2, true, false);
        t.on_key(0x41, true, false);
        t.on_key(0xA2, true, false);
        assert_eq!(t.on_key(0xA2, false, false), None);
        // マウス
        t.on_key(0xA0, true, false);
        t.reset();
        assert_eq!(t.on_key(0xA0, false, false), None);
    }

    #[test]
    fn alone_needs_no_other_modifier() {
        let mut t = AloneTracker::default();
        // 別の修飾キーを押しているときは単独ではない（呼ぶ側が知らせる）。
        t.on_key(0xA0, true, true);
        assert_eq!(t.on_key(0xA0, false, false), None);
        // Ctrl を押して、Shift を押して離して、Ctrl を離す（Shift を押したとき、Ctrl が押されて
        // いることは呼ぶ側が知らせる）。
        t.on_key(0xA2, true, false);
        t.on_key(0xA0, true, true);
        assert_eq!(t.on_key(0xA0, false, false), None);
        assert_eq!(t.on_key(0xA2, false, false), None);
        // その後は、また単独で使える。
        t.on_key(0xA2, true, false);
        assert_eq!(t.on_key(0xA2, false, false), Some(0xA2));
    }

    #[test]
    fn alone_ignores_stale_held_modifier() {
        let mut t = AloneTracker::default();
        // LWin を押したが、「離した」が届かなかった（Win+L でロックしたなど）。
        t.on_key(0x5B, true, false);
        // ほかの修飾キーは押されていない（呼ぶ側が知らせる）ので、RCtrl だけで効く。
        t.on_key(0xA3, true, false);
        assert_eq!(t.on_key(0xA3, false, false), Some(0xA3));
        // 残っていた覚えは捨てたので、LWin を押せば、繰り返しではなく新しい押下になる。
        t.on_key(0x5B, true, false);
        assert_eq!(t.on_key(0x5B, false, false), Some(0x5B));
    }

    #[test]
    fn remap_sequences() {
        let down = remap_events(&hk("Ctrl+Shift+Esc"), RemapPhase::Down);
        assert_eq!(down.as_slice(), &[(0x11, false), (0x10, false), (0x1B, false)]);
        let up = remap_events(&hk("Ctrl+Shift+Esc"), RemapPhase::Up);
        assert_eq!(up.as_slice(), &[(0x1B, true), (0x10, true), (0x11, true)]);
        let repeat = remap_events(&hk("Ctrl+Shift+Esc"), RemapPhase::Repeat);
        assert_eq!(repeat.as_slice(), &[(0x1B, false)]);
        // 修飾キーそのもの。
        assert_eq!(remap_events(&hk("RCtrl"), RemapPhase::Down).as_slice(), &[(0xA3, false)]);
        assert_eq!(remap_events(&hk("Ctrl"), RemapPhase::Up).as_slice(), &[(0x11, true)]);
        let all = remap_events(&hk("Ctrl+Shift+Alt+Win+A"), RemapPhase::Down);
        assert_eq!(all.as_slice().len(), 5);
    }

    #[test]
    fn remap_tracker_releases_what_was_pressed() {
        let mut t = RemapTracker::default();
        assert_eq!(t.repeat(0x14, 0), None);
        t.start(0x14, hk("Ctrl"), 0);
        assert_eq!(t.repeat(0x14, 30), Some((hk("Ctrl"), RemapPhase::Repeat)));
        assert_eq!(t.release(0x14), Some(hk("Ctrl")));
        assert_eq!(t.release(0x14), None);
        // 2 つ同時に。
        t.start(0x14, hk("Ctrl"), 0);
        t.start(0xA5, hk("Esc"), 0);
        assert_eq!(t.release(0xA5), Some(hk("Esc")));
        assert_eq!(t.release(0x14), Some(hk("Ctrl")));
    }

    #[test]
    fn remap_tracker_stale_press() {
        let mut t = RemapTracker::default();
        t.start(0x14, hk("Ctrl"), 1000);
        assert_eq!(t.repeat(0x14, 1000 + REMAP_STALE_MS + 1), Some((hk("Ctrl"), RemapPhase::Up)));
        assert_eq!(t.release(0x14), None);
        // 時刻が一周しても差で比べる。
        t.start(0x14, hk("Ctrl"), u32::MAX - 10);
        assert_eq!(t.repeat(0x14, 20), Some((hk("Ctrl"), RemapPhase::Repeat)));
    }

    #[test]
    fn key_set() {
        let mut s = KeySet::default();
        s.insert(0x1B);
        s.insert(0xFF);
        assert!(s.take(0x1B));
        assert!(!s.take(0x1B));
        assert!(s.take(0xFF));
        assert!(!s.take(0x41));
    }

    #[test]
    fn key_set_contains() {
        let mut s = KeySet::default();
        assert!(!s.contains(0x41));
        s.insert(0x41);
        assert!(s.contains(0x41));
        assert!(s.contains(0x41));
        assert!(s.take(0x41));
        assert!(!s.contains(0x41));
    }

    #[test]
    fn no_key_up_keys() {
        for vk in 0xF0..=0xF6 {
            assert!(no_key_up(vk));
        }
        assert!(!no_key_up(0xEF));
        assert!(!no_key_up(0xF7));
        assert!(!no_key_up(0x14));
    }

    #[test]
    fn swallowed_keys_repeat_and_release() {
        let mut s = SwallowedKeys::default();
        assert!(!s.repeat(0xA2, 0));
        s.insert(0xA2, 100);
        // 押しっぱなしの繰り返しは握りつぶす。
        assert!(s.repeat(0xA2, 130));
        assert!(s.repeat(0xA2, 160));
        // 別のキーは関係ない。
        assert!(!s.repeat(0x41, 160));
        // 離したら忘れる。
        assert!(s.take(0xA2));
        assert!(!s.take(0xA2));
        assert!(!s.repeat(0xA2, 200));
    }

    #[test]
    fn swallowed_keys_stale_press() {
        let mut s = SwallowedKeys::default();
        s.insert(0x1B, 1000);
        // 「離した」を見逃していた。新しい押下として通し、覚えを消す。
        assert!(!s.repeat(0x1B, 1000 + SWALLOW_STALE_MS + 1));
        assert!(!s.take(0x1B));
        // 繰り返しが届き続ければ古くならない。
        s.insert(0x1B, 0);
        for i in 1..10 {
            assert!(s.repeat(0x1B, i * 1000));
        }
        // 時刻が一周しても差で比べる。
        s.insert(0x0D, u32::MAX - 10);
        assert!(s.repeat(0x0D, 20));
    }

    #[test]
    fn swallowed_keys_ignore_keys_without_up() {
        let mut s = SwallowedKeys::default();
        s.insert(0xF0, 0);
        // 英数キーは「離した」が届かないので覚えない。すぐにもう一度押しても通す。
        assert!(!s.repeat(0xF0, 10));
        assert!(!s.take(0xF0));
    }

    #[test]
    fn wheel_counts_whole_notches() {
        let mut w = WheelAccumulator::default();
        // 普通のホイールは 1 回ごとに 1 段。
        assert!(w.feed(120, 0));
        assert!(w.feed(120, 10));
        assert!(w.feed(-120, 20));
        // 高分解能のホイールは、120 に達したときだけ。
        let mut w = WheelAccumulator::default();
        let fired: Vec<bool> = (0..8).map(|i| w.feed(30, i * 10)).collect();
        assert_eq!(fired, [false, false, false, true, false, false, false, true]);
        // 余りは持ち越す。
        let mut w = WheelAccumulator::default();
        assert!(!w.feed(100, 0));
        assert!(w.feed(100, 10)); // 200 → 1 段、80 を持ち越す
        assert!(!w.feed(0, 20));
        assert!(w.feed(40, 30));
    }

    #[test]
    fn wheel_resets_on_direction_change_or_pause() {
        let mut w = WheelAccumulator::default();
        assert!(!w.feed(90, 0));
        // 向きが変わったら、足した量を捨てる。
        assert!(!w.feed(-90, 10));
        assert!(w.feed(-30, 20));
        // しばらく回さなかったら捨てる。
        let mut w = WheelAccumulator::default();
        assert!(!w.feed(90, 0));
        assert!(!w.feed(90, WHEEL_RESET_MS + 1));
        assert!(w.feed(30, WHEEL_RESET_MS + 2));
    }

    #[test]
    fn wheel_delta_sign() {
        assert_eq!(wheel_delta(120 << 16), 120);
        assert_eq!(wheel_delta(((-120i16) as u16 as u32) << 16), -120);
        assert_eq!(wheel_delta(((-30i16) as u16 as u32) << 16), -30);
        assert_eq!(wheel_delta(0), 0);
    }

    #[test]
    fn mouse_events() {
        assert_eq!(
            mouse_event(0x0207, 0),
            Some(MouseEvent::Button { button: MouseButton::Middle, down: true })
        );
        assert_eq!(
            mouse_event(0x020C, 2 << 16),
            Some(MouseEvent::Button { button: MouseButton::X2, down: false })
        );
        assert_eq!(mouse_event(0x020A, 120 << 16), Some(MouseEvent::Wheel { up: true }));
        assert_eq!(
            mouse_event(0x020A, u32::from((-120i16) as u16) << 16),
            Some(MouseEvent::Wheel { up: false })
        );
        assert_eq!(mouse_event(0x0200, 0), None);
        assert_eq!(trigger_button(MouseButton::Left), None);
        assert_eq!(trigger_button(MouseButton::X1), Some(MouseButtonTrigger::X1));
    }

    fn rule(trigger: &str, action: Action) -> Rule {
        Rule {
            name: String::new(),
            trigger: Trigger::parse(trigger).unwrap(),
            apps: Vec::new(),
            exclude_apps: Vec::new(),
            action,
        }
    }

    #[test]
    fn table_groups_rules() {
        let rules = vec![
            rule("Ctrl+A", Action::PastePlain),
            rule("RCtrl", Action::Block),
            rule("HankakuZenkaku", Action::ShowList),
            rule("Ctrl+WheelUp", Action::ToggleTopmost),
            rule("DoubleShift", Action::ClipboardHistory),
            rule("Typed:btw", Action::PastePlain),
            rule("TypedEnd:addr", Action::PastePlain),
            rule("LCtrl+A", Action::Block),
            rule("CapsLock", Action::RemapKey { to: hk("Ctrl") }),
        ];
        let t = RuleTable::build(&rules);
        assert_eq!(t.keys(0x41), &[0, 7]);
        assert_eq!(t.keys(0x19), &[2]);
        assert_eq!(t.keys(0x14), &[8]);
        assert!(t.keys(0x42).is_empty());
        assert!(t.keys(0x1000).is_empty());
        assert_eq!(t.alone(), &[1]);
        assert_eq!(t.double(Modifier::Shift), &[4]);
        assert!(t.double(Modifier::Ctrl).is_empty());
        assert_eq!(t.mouse(MouseButtonTrigger::WheelUp), &[3]);
        assert!(t.mouse(MouseButtonTrigger::WheelDown).is_empty());
        assert_eq!(t.typed().len(), 2);
        assert_eq!(t.typed_rule(1), 6);
        assert!(t.has_typed_end());
        assert_eq!(remap_target(&rules[8]), Some(hk("Ctrl")));
        assert!(is_remap(&rules[8]));
        assert!(!is_remap(&rules[0]));
    }

    // --- 入力待ち受け ---

    fn run(machine: &mut CaptureMachine, events: &[(CaptureInput, u32)]) -> CaptureStatus {
        let mut last = CaptureStatus::Waiting;
        for (input, now) in events {
            last = machine.feed(*input, *now);
            if last != CaptureStatus::Waiting {
                return last;
            }
        }
        last
    }

    fn key(vk: u32, down: bool) -> CaptureInput {
        CaptureInput::Key { vk, down }
    }

    fn finished(status: CaptureStatus) -> Option<String> {
        match status {
            CaptureStatus::Finished(t) => t.map(|t| t.format()),
            CaptureStatus::Waiting => Some("(waiting)".into()),
        }
    }

    #[test]
    fn capture_combination() {
        let mut m = CaptureMachine::new(false, 0);
        let s = run(&mut m, &[(key(0xA3, true), 10), (key(0xA0, true), 20), (key(0x41, true), 30)]);
        assert_eq!(finished(s).as_deref(), Some("Ctrl+Shift+A"));
        let mut m = CaptureMachine::new(true, 0);
        let s = run(&mut m, &[(key(0xA3, true), 10), (key(0xA0, true), 20), (key(0x41, true), 30)]);
        assert_eq!(finished(s).as_deref(), Some("RCtrl+LShift+A"));
        // 両側押していれば、どちらでも。
        let mut m = CaptureMachine::new(true, 0);
        let s = run(&mut m, &[(key(0xA2, true), 10), (key(0xA3, true), 20), (key(0x41, true), 30)]);
        assert_eq!(finished(s).as_deref(), Some("Ctrl+A"));
    }

    #[test]
    fn capture_bare_and_special_keys() {
        let mut m = CaptureMachine::new(false, 0);
        assert_eq!(finished(m.feed(key(0x7C, true), 5)).as_deref(), Some("F13"));
        // 半角/全角はそろえる。
        let mut m = CaptureMachine::new(false, 0);
        assert_eq!(finished(m.feed(key(0xF3, true), 5)).as_deref(), Some("Kanji"));
        // 表に無いキーは見なかったことにする。
        let mut m = CaptureMachine::new(false, 0);
        assert_eq!(m.feed(key(0xE8, true), 5), CaptureStatus::Waiting);
        // Ctrl+Esc はきっかけになる。
        let mut m = CaptureMachine::new(false, 0);
        let s = run(&mut m, &[(key(0xA2, true), 1), (key(0x1B, true), 2)]);
        assert_eq!(finished(s).as_deref(), Some("Ctrl+Esc"));
    }

    #[test]
    fn capture_escape_and_timeout() {
        let mut m = CaptureMachine::new(false, 0);
        assert_eq!(m.feed(key(0x1B, true), 5), CaptureStatus::Finished(None));
        let mut m = CaptureMachine::new(false, 100);
        assert_eq!(m.feed(CaptureInput::Tick, 100 + CAPTURE_TIMEOUT_MS), CaptureStatus::Waiting);
        assert_eq!(m.feed(CaptureInput::Tick, 101 + CAPTURE_TIMEOUT_MS), CaptureStatus::Finished(None));
        // 時刻が一周しても。
        let mut m = CaptureMachine::new(false, u32::MAX - 5);
        assert_eq!(m.feed(CaptureInput::Tick, 10), CaptureStatus::Waiting);
    }

    #[test]
    fn capture_modifier_alone_after_window() {
        let mut m = CaptureMachine::new(false, 0);
        let s = run(&mut m, &[(key(0xA3, true), 10), (key(0xA3, true), 40), (key(0xA3, false), 100)]);
        assert_eq!(s, CaptureStatus::Waiting);
        assert!(m.waiting_second_tap());
        assert_eq!(m.feed(CaptureInput::Tick, 100 + CAPTURE_DOUBLE_MS), CaptureStatus::Waiting);
        assert_eq!(finished(m.feed(CaptureInput::Tick, 101 + CAPTURE_DOUBLE_MS)).as_deref(), Some("Ctrl"));
        let mut m = CaptureMachine::new(true, 0);
        run(&mut m, &[(key(0xA3, true), 10), (key(0xA3, false), 100)]);
        assert_eq!(finished(m.feed(CaptureInput::Tick, 600)).as_deref(), Some("RCtrl"));
        // Win は常に左右を書く。
        let mut m = CaptureMachine::new(false, 0);
        run(&mut m, &[(key(0x5C, true), 10), (key(0x5C, false), 100)]);
        assert_eq!(finished(m.feed(CaptureInput::Tick, 600)).as_deref(), Some("RWin"));
    }

    #[test]
    fn capture_double_tap() {
        let mut m = CaptureMachine::new(true, 0);
        let s = run(
            &mut m,
            &[(key(0xA0, true), 10), (key(0xA0, false), 80), (key(0xA1, true), 300)],
        );
        assert_eq!(finished(s).as_deref(), Some("DoubleShift"));
        // 間が空きすぎたら、1 回目で決まる。
        let mut m = CaptureMachine::new(false, 0);
        let s = run(
            &mut m,
            &[(key(0xA4, true), 10), (key(0xA4, false), 80), (key(0xA4, true), 80 + CAPTURE_DOUBLE_MS + 1)],
        );
        assert_eq!(finished(s).as_deref(), Some("Alt"));
        // Win の 2 回目は、1 回目の単独で決める。
        let mut m = CaptureMachine::new(false, 0);
        let s = run(&mut m, &[(key(0x5B, true), 10), (key(0x5B, false), 80), (key(0x5B, true), 200)]);
        assert_eq!(finished(s).as_deref(), Some("LWin"));
    }

    #[test]
    fn capture_other_modifier_restarts() {
        let mut m = CaptureMachine::new(false, 0);
        let s = run(
            &mut m,
            &[
                (key(0xA2, true), 10),
                (key(0xA2, false), 50),
                (key(0xA0, true), 100),
                (key(0x42, true), 150),
            ],
        );
        assert_eq!(finished(s).as_deref(), Some("Shift+B"));
        // 組み合わせの途中で離した修飾キーは、単独にならない。
        let mut m = CaptureMachine::new(false, 0);
        let s = run(
            &mut m,
            &[
                (key(0xA2, true), 10),
                (key(0xA0, true), 20),
                (key(0xA0, false), 30),
                (key(0xA2, false), 40),
            ],
        );
        assert_eq!(s, CaptureStatus::Waiting);
        assert!(!m.waiting_second_tap());
    }

    #[test]
    fn capture_mouse() {
        let mut m = CaptureMachine::new(false, 0);
        let s = run(
            &mut m,
            &[(key(0xA2, true), 10), (CaptureInput::Mouse(MouseButtonTrigger::WheelDown), 20)],
        );
        assert_eq!(finished(s).as_deref(), Some("Ctrl+WheelDown"));
        let mut m = CaptureMachine::new(false, 0);
        assert_eq!(
            finished(m.feed(CaptureInput::Mouse(MouseButtonTrigger::X1), 5)).as_deref(),
            Some("MouseX1")
        );
        let mut m = CaptureMachine::new(true, 0);
        let s = run(
            &mut m,
            &[(key(0xA5, true), 10), (CaptureInput::Mouse(MouseButtonTrigger::Middle), 20)],
        );
        assert_eq!(finished(s).as_deref(), Some("RAlt+MouseMiddle"));
    }

    #[test]
    fn capture_seeded_modifier() {
        // 待ち受けを始める前から Ctrl を押していた。そのまま A を押せば Ctrl+A。
        let mut m = CaptureMachine::new(true, 0);
        m.seed_held(HeldMods { rctrl: true, ..HeldMods::default() });
        assert!(m.holding_modifier());
        assert_eq!(finished(m.feed(key(0x41, true), 10)).as_deref(), Some("RCtrl+A"));
        // Ctrl を離してから A を押せば A だけ。離しても、単独の Ctrl とはみなさない。
        let mut m = CaptureMachine::new(false, 0);
        m.seed_held(HeldMods { lctrl: true, ..HeldMods::default() });
        assert_eq!(m.feed(key(0xA2, false), 10), CaptureStatus::Waiting);
        assert!(!m.holding_modifier());
        assert!(!m.waiting_second_tap());
        assert_eq!(finished(m.feed(key(0x41, true), 20)).as_deref(), Some("A"));
    }

    #[test]
    fn captured_strings_parse_back() {
        for text in ["RCtrl+LShift+A", "Ctrl", "RWin", "DoubleAlt", "Ctrl+WheelUp", "F13"] {
            assert_eq!(Trigger::parse(text).unwrap().format(), text);
        }
    }
}
