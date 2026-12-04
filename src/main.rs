//! アタイの貼り付け — エントリーポイント。
//!
//! Excel 使用時に `Ctrl+B` を `Ctrl+Shift+V` にリマップする常駐アプリ。
//! キーの組み合わせと対象アプリは設定画面（[`settings_window`]）で変えられる。
//!
//! ## スレッド構成
//! - **フックスレッド**: 低レベルキーボードフックを設置し、メッセージループを回して
//!   フックのコールバック配信を受ける（LL フックにはメッセージループが必須）。
//! - **メインスレッド**: タスクトレイ（[`tray`]）を保持し、メニュー操作を
//!   チャネル経由で受け取ってアイコン切替・自動起動切替・終了処理を行う。
//!   トレイは専用のスレッドでメッセージループを回すため、メインスレッドは
//!   チャネル受信に専念できる。終了要求を受けたときは、更新の入れ替えが
//!   実行中であれば（上限付きで）完了を待ってから終了する
//!   （[`wait_for_update_to_finish`]）。
//! - **入力モード表示スレッド**: IME の入力モードを監視し、切り替えた瞬間に
//!   画面中央へ表示する（[`ime_indicator`]）。独自のメッセージループを持ち、
//!   終了時に WM_QUIT を送って止める。
//! - **キー割り当ての実行スレッド**: フックが捕まえたキー割り当ての動作（キーを送る・
//!   プログラムを開く・書式なし貼り付けなど）を実行する（[`actions`]）。フックの中で
//!   時間のかかることをしないため。
//! - **設定画面スレッド**: 設定画面を開いている間だけ動く（[`settings_window`]）。
//!   キー割り当て画面（[`hotkey_window`]）も同じ。
//!   保存した内容はチャネルでメインスレッドへ送り、メインスレッドが反映する。
//! - **更新スレッド**: 更新の確認・ダウンロード・適用を行う。通信が起動や
//!   キー操作を妨げないよう、必ず別スレッドで実行する。多重実行の防止は
//!   `update::run` 内部で行う。動いている間の定期的な確認のきっかけは、
//!   10 分おきに [`TrayMessage::UpdateTick`] を送る小さなスレッドが作る。
//!
//! ## 一時停止
//! トレイの「30 分間 一時停止」で、値貼り付け・キー割り当て・クリップボードの履歴（記録と、
//! 一覧を出すキー）・入力モードの表示を、まとめて止める。止めるのはメインスレッドが持つ
//! 「いつまで止めるか」（`paused_until`）だけで、settings.json や機能ごとの ON/OFF は
//! 変えない。設定を反映するところ（[`apply_settings`]・[`configure_hotkeys`]・
//! [`apply_pause`]）はどれもこれを見て、止めている間は機能を動かさない。解除したときは、
//! その時点の設定をそのまま反映する。解除の時刻は、[`TrayMessage::PauseTick`] を送る
//! 小さなスレッドのきっかけで確かめる。

// 本番（release）ビルドではコンソールウィンドウを出さない。
// デバッグビルドではパニック出力などを確認できるよう残す。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod excel_check;
mod actions;
mod clip_history;
mod clip_image_store;
mod clip_images;
mod clip_store;
mod snippet_window;
mod snippets;
mod history_window;
mod hotkey_rules;
mod hotkey_window;
mod http;
mod ime_indicator;
mod ime_logic;
mod keyboard;
mod macro_exec;
mod macro_window;
mod macros;
mod mouse_input;
mod ocr;
mod png;
mod process_picker;
mod remap_logic;
mod sendinput;
mod settings_window;
mod single_instance;
mod startup;
mod text_transform;
mod trigger_logic;
mod tray;
mod typed_buffer;
mod ui;
mod update;
mod update_logic;

// 仕様上のファイル名 log.rs を保ちつつ、`log` クレートと名前が衝突しないよう
// モジュール名は logging とする。
#[path = "log.rs"]
mod logging;

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{LPARAM, WPARAM};

use update_logic::Trigger;

/// 使い方のページ（トレイメニューの「使い方を開く」）。
const HELP_URL: &str = "https://github.com/Yu5rin/MyPaste#readme";

/// トレイメニューで切り替えた状態を保存できなかったときに知らせる。
fn report_save(result: Result<(), String>) {
    if let Err(e) = result {
        log::error!("設定を保存できませんでした: {e}");
        notice_in_background(format!(
            "切り替えた状態を保存できませんでした。\n\
             今回の起動中は切り替えた状態で動きますが、次回の起動では元に戻ります。\n\n詳細: {e}"
        ));
    }
}

/// 失敗のお知らせを、別のスレッドで出す。メインスレッドで出すと、閉じるまでトレイの操作や
/// 終了の要求（更新で入れ替えたあとの終了も）を受け取れなくなるため。
fn notice_in_background(text: String) {
    thread::spawn(move || {
        update::notice_box(&text, MB_OK | MB_ICONERROR);
    });
}

/// 動いている間の更新確認の時刻かを確かめる間隔。
const UPDATE_TICK: Duration = Duration::from_secs(10 * 60);
/// 一時停止する長さ。
const PAUSE_DURATION: Duration = Duration::from_secs(30 * 60);
/// 一時停止を解除する時刻かを確かめる間隔。
const PAUSE_TICK: Duration = Duration::from_secs(30);
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};

/// タスクトレイのメニュー操作をメインスレッドへ伝えるメッセージ。
pub enum TrayMessage {
    /// ON/OFF 切替
    Toggle,
    /// 自動起動 ON/OFF 切替
    ToggleStartup,
    /// 入力モード表示 ON/OFF 切替
    ToggleImeIndicator,
    /// 一時停止する・解除する
    TogglePause,
    /// 一時停止を解除する時刻か確かめる（30 秒おき）
    PauseTick,
    /// 設定画面を開く
    OpenSettings,
    /// 設定画面で保存された（settings.json への書き込みは済んでいる。反映だけ行う）
    SettingsSaved(Box<config::Settings>),
    /// 設定画面で設定を読み込んだ（settings.json の置き換えは済んでいる。キー割り当ても含めて反映する）
    SettingsImported(Box<config::Settings>),
    /// キー割り当て ON/OFF 切替
    ToggleHotkeys,
    /// クリップボードの履歴 ON/OFF 切替
    ToggleHistory,
    /// 使い方（README）をブラウザで開く
    OpenHelp,
    /// キー割り当て画面を開く
    OpenHotkeys,
    /// 値貼り付けのキーとキー割り当ての一覧を表示する
    ShowList,
    /// 定型文の画面を開く
    OpenSnippets,
    /// キー割り当て画面で保存された（settings.json への書き込みは済んでいる。反映だけ行う）
    HotkeysSaved(Vec<config::HotkeyRuleSetting>),
    /// 更新を確認（メニューからの手動操作）
    CheckUpdate,
    /// 動いている間の定期的な更新確認の時刻か確かめる（10 分おき）
    UpdateTick,
    /// 更新ファイルのダウンロード進捗（パーセント）
    UpdateProgress(u64),
    /// 更新処理が終わった（進捗表示を戻す）
    UpdateFinished,
    /// 終了
    Quit,
}

fn main() {
    logging::init();
    // 設定のバックアップの名前は、現地時刻で付ける。
    config::set_local_clock(local_stamp);
    // 二重起動は、何も表示せずに終わる（すでに動いている方をそのまま使ってもらう）。
    let Some(_instance) = single_instance::acquire() else {
        return;
    };
    let mut settings = config::Settings::load();
    // 動作の記録は設定で ON にしたときだけ残す（開発用のビルドでは常に残す）。
    logging::set_enabled(settings.log.enabled);
    log_startup(&settings);
    for note in config::take_migration_notes() {
        log::info!("{note}");
    }
    if let Some(problem) = config::take_load_problem() {
        // 黙って既定値で動くと、設定が消えたように見える。起動を止めないよう別のスレッドで知らせる。
        log::warn!("{problem}");
        thread::spawn(move || {
            update::notice_box(&problem, MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING);
        });
    }

    // 前回の更新で残った .old があれば削除する。
    update::cleanup_old();
    // 実行ファイルを移したあとでも自動起動が効くよう、ショートカットの先を合わせ直す
    // （COM を使うので、起動を待たせないよう別のスレッドで行う）。
    thread::spawn(startup::refresh);

    // キーリマップのキーと対象アプリを、フックを設置する前に決めておく。
    keyboard::set_enabled(settings.remap.enabled);
    keyboard::set_rules_enabled(settings.hotkeys_enabled);
    let hotkey = configure_remap(&settings);
    configure_hotkeys(&settings, false);
    // キー割り当ての動作を実行するスレッド。フックより先に始めておく。
    actions::set_snippets(settings.snippets.clone());
    let action_worker = actions::start();

    // --- フックスレッドを起動し、そのスレッド ID を受け取る ---
    // 設置に失敗した場合は Err(エラー内容) が届く。詳細をダイアログに出せるよう
    // スレッド ID だけでなくエラーメッセージも受け渡せる型にしている。
    let (id_tx, id_rx) = mpsc::channel::<Result<u32, String>>();
    let hook_thread = thread::spawn(move || hook_thread_main(id_tx));
    let hook_tid = match id_rx.recv() {
        Ok(Ok(tid)) => tid,
        Ok(Err(e)) => {
            log::error!("フックスレッドの初期化に失敗したため終了します: {e}");
            // 本番ビルドはロガーを初期化しないため、これを出さないと利用者には
            // 「起動しても何も起きない」ようにしか見えない。
            update::notice_box(
                &format!(
                    "キーボードフックの設置に失敗したため、アプリを起動できません。\n\n\
                     他のキーボード関連ソフトと競合している可能性があります。\n\n詳細: {e}"
                ),
                MB_OK | MB_ICONERROR,
            );
            let _ = hook_thread.join();
            return;
        }
        Err(_) => {
            // フックスレッドが応答を送らずに終了した（パニックなど）。
            log::error!("フックスレッドから応答がなかったため終了します");
            update::notice_box(
                "キーボードフックの初期化中に問題が発生したため、アプリを起動できません。",
                MB_OK | MB_ICONERROR,
            );
            let _ = hook_thread.join();
            return;
        }
    };

    // --- タスクトレイを構築 ---
    // 起動時の状態（キーリマップは ON、自動起動は現在の設定）をメニューに反映する。
    let (tx, rx) = mpsc::channel::<TrayMessage>();
    // --- 入力モード表示を開始（失敗してもこの機能が動かないだけで、起動は続ける） ---
    let ime_indicator = ime_indicator::start(&settings.ime_indicator);

    let tray = match tray::build(
        tx.clone(),
        tray::State {
            remap_hotkey: hotkey.format(),
            remap: keyboard::is_enabled(),
            hotkeys: keyboard::rules_enabled(),
            history: settings.clipboard_history.enabled,
            ime_indicator: ime_indicator.is_some() && ime_indicator::is_enabled(),
            startup: startup::is_enabled(),
            paused_until: None,
        },
    ) {
        Ok(t) => t,
        Err(e) => {
            log::error!("トレイ初期化失敗: {e}");
            // フック設置失敗の場合と同様、本番ビルドではログが出ないため
            // MessageBox で知らせる（さもないと無言で終了してしまう）。
            update::notice_box(
                &format!(
                    "タスクトレイの初期化に失敗したため、アプリを起動できません。\n\n詳細: {e}"
                ),
                MB_OK | MB_ICONERROR,
            );
            if let Some(indicator) = ime_indicator {
                indicator.stop();
            }
            post_quit(hook_tid);
            let _ = hook_thread.join();
            return;
        }
    };

    // --- 起動時の更新確認（設定で有効な場合のみ、1 日 1 回まで） ---
    // 通信が起動を妨げないよう別スレッドで行う。
    if settings.update.check_on_startup {
        let tx_update = tx.clone();
        let settings_for_update = settings.clone();
        thread::spawn(move || update::run(settings_for_update, tx_update, Trigger::Startup));
    }
    if let Some(notice) = update::auto_updated_notice() {
        tray.notify(&notice);
    }

    // --- 動いている間の定期的な更新確認のきっかけ ---
    // 間隔は設定（check_every_hours）と前回の確認の時刻で、メインスレッドが決める
    // （設定を変えたらすぐ効き、スリープしていた間も時計で数える）。
    {
        let tx_tick = tx.clone();
        thread::spawn(move || loop {
            thread::sleep(UPDATE_TICK);
            if tx_tick.send(TrayMessage::UpdateTick).is_err() {
                break;
            }
        });
    }

    // --- 一時停止を解除する時刻か確かめるきっかけ ---
    {
        let tx_tick = tx.clone();
        thread::spawn(move || loop {
            thread::sleep(PAUSE_TICK);
            if tx_tick.send(TrayMessage::PauseTick).is_err() {
                break;
            }
        });
    }
    // 一時停止しているときは、解除する日時（スリープしていた間も数えるよう、時計で持つ）。
    let mut paused_until: Option<SystemTime> = None;

    // --- メインループ: トレイのメニュー操作を処理 ---
    for msg in rx {
        // 一時停止している間は、機能ごとの ON/OFF をメニューで選べないようにしてある。
        // 万一届いても、止めている機能を動かさないよう受け付けない。
        if paused_until.is_some()
            && matches!(
                msg,
                TrayMessage::Toggle
                    | TrayMessage::ToggleHotkeys
                    | TrayMessage::ToggleHistory
                    | TrayMessage::ToggleImeIndicator
            )
        {
            continue;
        }
        let paused = paused_until.is_some();
        match msg {
            TrayMessage::TogglePause => {
                paused_until = if paused {
                    log::info!("一時停止を解除しました");
                    None
                } else {
                    log::info!("{} 分間、一時停止します", PAUSE_DURATION.as_secs() / 60);
                    Some(SystemTime::now() + PAUSE_DURATION)
                };
                apply_pause(&settings, &tray, ime_indicator.is_some(), paused_until);
            }
            TrayMessage::PauseTick => {
                let Some(until) = paused_until else {
                    continue;
                };
                let now = SystemTime::now();
                if tray::minutes_left(until, now) == 0 {
                    log::info!("一時停止の時間が過ぎたため、解除しました");
                    paused_until = None;
                    apply_pause(&settings, &tray, ime_indicator.is_some(), None);
                    tray.notify("一時停止を終えて、元の動作に戻りました。");
                } else if until.duration_since(now).is_ok_and(|left| left > PAUSE_DURATION) {
                    // 時計が戻された。止める長さが 30 分を超えないようにする。
                    paused_until = Some(now + PAUSE_DURATION);
                    tray.update(|s| s.paused_until = paused_until);
                }
            }
            TrayMessage::Toggle => {
                let on = keyboard::toggle();
                settings.remap.enabled = on;
                tray.update(|s| s.remap = on);
                report_save(config::save_remap_enabled(on));
                log::info!("値貼り付け: {}", if on { "有効" } else { "無効" });
            }
            TrayMessage::ToggleStartup => match startup::toggle() {
                Ok(enabled) => {
                    tray.update(|s| s.startup = enabled);
                    log::info!("自動起動: {}", if enabled { "有効" } else { "無効" })
                }
                Err(e) => {
                    log::error!("自動起動設定失敗: {e}");
                    tray.update(|s| s.startup = startup::is_enabled());
                    notice_in_background(format!(
                        "Windows の起動時に実行する設定を、切り替えられませんでした。\n\n詳細: {e}"
                    ));
                }
            },
            TrayMessage::ToggleHistory => {
                let on = !settings.clipboard_history.enabled;
                settings.clipboard_history.enabled = on;
                settings.clipboard_history.opacity = actions::history_opacity();
                settings.clipboard_history.keep_open = actions::history_keep_open();
                configure_hotkeys(&settings, paused);
                tray.update(|s| s.history = on);
                report_save(config::save_clipboard_history_enabled(on));
                log::info!("クリップボードの履歴: {}", if on { "有効" } else { "無効" });
            }
            TrayMessage::OpenHelp => update::open_in_browser(HELP_URL),
            TrayMessage::ToggleImeIndicator => {
                if ime_indicator.is_none() {
                    // 起動時に表示ウィンドウを作れなかった。切り替えても動かないので知らせる。
                    notice_in_background(
                        "入力モード表示を開始できなかったため、切り替えられません。".to_string(),
                    );
                    continue;
                }
                let on = !ime_indicator::is_enabled();
                ime_indicator::set_enabled(on);
                settings.ime_indicator.enabled = on;
                tray.update(|s| s.ime_indicator = on);
                // 次回の起動でも同じ状態になるよう settings.json に保存する。
                if let Err(e) = config::save_ime_indicator_enabled(on) {
                    log::error!("入力モード表示の設定を保存できませんでした: {e}");
                    notice_in_background(format!(
                        "入力モード表示の設定を保存できませんでした。\n\
                         今回の起動中は切り替えた状態で動きますが、次回の起動では元に戻ります。\n\n詳細: {e}"
                    ));
                }
                log::info!("入力モード表示: {}", if on { "有効" } else { "無効" });
            }
            TrayMessage::OpenSettings => {
                // トレイで切り替えた入力モード表示の ON/OFF は settings にも入れてあるが、
                // 念のため実際の状態を渡す（一時停止で止めている間は、利用者が選んだ状態を渡す）。
                let mut current = settings.clone();
                if !paused {
                    current.ime_indicator.enabled = ime_indicator::is_enabled();
                }
                // 一覧の上で Shift+ホイールで変えた不透明度を出す（古い値で保存し直さないように）。
                settings.clipboard_history.opacity = actions::history_opacity();
                settings.clipboard_history.keep_open = actions::history_keep_open();
                current.clipboard_history.opacity = settings.clipboard_history.opacity;
                settings_window::open(tx.clone(), current, startup::is_enabled());
            }
            TrayMessage::SettingsSaved(saved) => {
                // 設定画面で変えられる項目だけを入れ替える（キー割り当て・定型文や、画面を開いて
                // いる間にトレイで切り替えたものを、画面を開いたときの古い値で戻さないように）。
                let saved = *saved;
                // 値貼り付けの ON/OFF はトレイで切り替えるので、画面を開いたときの値で戻さない。
                settings.remap.hotkey = saved.remap.hotkey;
                settings.remap.target_apps = saved.remap.target_apps;
                settings.ime_indicator = saved.ime_indicator;
                settings.log = saved.log;
                settings.update.check_on_startup = saved.update.check_on_startup;
                settings.update.check_every_hours = saved.update.check_every_hours;
                settings.update.mode = saved.update.mode;
                settings.clipboard_history = saved.clipboard_history;
                apply_settings(&settings, &tray, ime_indicator.is_some(), paused);
            }
            TrayMessage::SettingsImported(imported) => {
                // 読み込んだ設定（キー割り当て・定型文を含む）を、まとめて一度に反映する
                // （途中の状態で履歴の記録を止めて、保存した履歴を消してしまわないように）。
                settings = *imported;
                actions::set_snippets(settings.snippets.clone());
                apply_settings(&settings, &tray, ime_indicator.is_some(), paused);
            }
            TrayMessage::ToggleHotkeys => {
                let on = keyboard::toggle_rules();
                settings.hotkeys_enabled = on;
                tray.update(|s| s.hotkeys = on);
                report_save(config::save_hotkeys_enabled(on));
                log::info!("キー割り当て: {}", if on { "有効" } else { "無効" });
            }
            TrayMessage::OpenHotkeys => {
                hotkey_window::open(tx.clone(), settings.hotkeys.clone());
            }
            TrayMessage::ShowList => actions::show_assignment_list(),
            TrayMessage::OpenSnippets => snippet_window::open(),
            TrayMessage::HotkeysSaved(hotkeys) => {
                settings.hotkeys = hotkeys;
                // 一覧の上で Shift+ホイールで変えた不透明度を、古い値で戻さない。
                settings.clipboard_history.opacity = actions::history_opacity();
                settings.clipboard_history.keep_open = actions::history_keep_open();
                configure_hotkeys(&settings, paused);
            }
            TrayMessage::CheckUpdate => {
                // 手動確認。結果（最新である／失敗した）もダイアログで知らせる。
                let tx_update = tx.clone();
                let settings_for_update = settings.clone();
                thread::spawn(move || update::run(settings_for_update, tx_update, Trigger::Manual));
            }
            TrayMessage::UpdateTick => {
                let hours = settings.update.check_every_hours;
                if hours > 0
                    && !update::is_running()
                    && !update::is_backing_off()
                    && config::should_check_now(hours)
                {
                    log::info!("動いている間の更新確認（{hours} 時間おき）");
                    let tx_update = tx.clone();
                    let settings_for_update = settings.clone();
                    thread::spawn(move || update::run(settings_for_update, tx_update, Trigger::Periodic));
                }
            }
            TrayMessage::UpdateProgress(percent) => {
                tray.set_progress(percent);
            }
            TrayMessage::UpdateFinished => {
                tray.clear_progress();
            }
            TrayMessage::Quit => {
                log::info!("終了要求を受信");
                // 更新の入れ替え（exe ↔ .old ↔ .new のリネーム）が進行中に
                // プロセスを終了させると実行ファイルが壊れる恐れがあるため、
                // 完了を待ってから終了する（通信詰まりなどに備え上限を設ける）。
                wait_for_update_to_finish();
                break;
            }
        }
    }

    // --- 後始末: 画面・入力モード表示・フックスレッド・キー割り当ての実行スレッドを終了させて待つ ---
    settings_window::close();
    hotkey_window::close();
    snippet_window::close();
    if let Some(indicator) = ime_indicator {
        indicator.stop();
    }
    post_quit(hook_tid);
    let _ = hook_thread.join();
    action_worker.stop();
    log::info!("アタイの貼り付け 終了");
    log::logger().flush();
}

/// 今の現地時刻（設定のバックアップの名前に使う）。
fn local_stamp() -> config::Stamp {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    config::Stamp {
        year: t.wYear,
        month: t.wMonth as u8,
        day: t.wDay as u8,
        hour: t.wHour as u8,
        minute: t.wMinute as u8,
        second: t.wSecond as u8,
    }
}

/// 動作の記録の最初に、調査に要る情報（版・場所・設定）を残す。
fn log_startup(settings: &config::Settings) {
    log::info!("アタイの貼り付け v{} 起動", env!("CARGO_PKG_VERSION"));
    if let Ok(exe) = std::env::current_exe() {
        log::info!("実行ファイル: {}", exe.display());
    }
    if let Some(path) = config::settings_file() {
        log::info!("設定ファイル: {}", path.display());
    }
    log::info!(
        "設定: キー {} / 対象アプリ {:?} / 入力モード表示 {} / 起動時の更新確認 {} / \
         動いている間の更新確認 {} 時間おき（0 は確認しない） / 新しい版が出たら {}",
        settings.remap.hotkey,
        settings.remap.target_apps,
        if settings.ime_indicator.enabled { "ON" } else { "OFF" },
        if settings.update.check_on_startup { "ON" } else { "OFF" },
        settings.update.check_every_hours,
        update_logic::UpdateMode::from_setting(&settings.update.mode).as_setting(),
    );
}

/// 設定（設定画面で保存したもの・読み込んだもの）を、フック・入力モード表示・トレイメニューへ
/// 反映する。一時停止している間（`paused`）は、機能を動かさずに設定だけ覚えておく
/// （解除したときに [`apply_pause`] で反映する）。
fn apply_settings(settings: &config::Settings, tray: &tray::Menu, indicator_running: bool, paused: bool) {
    let hotkey = configure_remap(settings);
    configure_hotkeys(settings, paused);
    let was_logging = logging::is_enabled();
    logging::set_enabled(settings.log.enabled);
    if logging::is_enabled() && !was_logging {
        // 記録を始めたので、調査に要る情報（版・設定）を最初に残す。
        log_startup(settings);
    }
    ime_indicator::set_params(ime_indicator::Params::from_settings(&settings.ime_indicator));
    if indicator_running {
        ime_indicator::set_enabled(settings.ime_indicator.enabled && !paused);
    }
    keyboard::set_enabled(settings.remap.enabled && !paused);
    keyboard::set_rules_enabled(settings.hotkeys_enabled && !paused);
    // メニューのチェックは、利用者が選んだ状態を出す（一時停止で止めていても）。
    tray.update(|s| {
        s.remap_hotkey = hotkey.format();
        s.remap = settings.remap.enabled;
        s.hotkeys = settings.hotkeys_enabled;
        s.history = settings.clipboard_history.enabled;
        s.ime_indicator = indicator_running && settings.ime_indicator.enabled;
        s.startup = startup::is_enabled();
    });
    log::info!("設定を反映しました（キー: {}）", hotkey.format());
}

/// 一時停止する・解除する。止めるときは利用者の入力に関わる機能をすべて止め、解除するときは
/// その時点の設定（止めている間に設定画面で変えたものも）をそのまま反映する。
/// settings.json と、機能ごとの ON/OFF の設定は変えない。
fn apply_pause(
    settings: &config::Settings,
    tray: &tray::Menu,
    indicator_running: bool,
    paused_until: Option<SystemTime>,
) {
    let paused = paused_until.is_some();
    keyboard::set_enabled(settings.remap.enabled && !paused);
    keyboard::set_rules_enabled(settings.hotkeys_enabled && !paused);
    configure_hotkeys(settings, paused);
    if indicator_running {
        ime_indicator::set_enabled(settings.ime_indicator.enabled && !paused);
    }
    tray.update(|s| {
        s.remap = settings.remap.enabled;
        s.hotkeys = settings.hotkeys_enabled;
        s.history = settings.clipboard_history.enabled;
        s.ime_indicator = indicator_running && settings.ime_indicator.enabled;
        s.paused_until = paused_until;
    });
}

/// キー割り当てとクリップボードの履歴の設定を読み取ってフックへ渡す。使えない割り当ては
/// 記録に残して飛ばす。一時停止している間（`paused`）は、履歴の記録と一覧を出すキーを止める
/// （覚えている履歴は消さない）。
fn configure_hotkeys(settings: &config::Settings, paused: bool) {
    let (rules, problems) = hotkey_rules::compile(&settings.hotkeys);
    for problem in problems {
        log::warn!("{problem}");
    }
    log::info!("キー割り当て: {} 件を使います", rules.len());
    let assigned = rules
        .iter()
        .any(|r| r.action == hotkey_rules::Action::ClipboardHistory);
    keyboard::set_rules(rules);

    let history = clip_history::Config::from_settings(&settings.clipboard_history);
    if let Some(problem) = &history.problem {
        log::warn!("クリップボードの履歴: {problem}");
    }
    let (hotkey, double_tap) = if history.enabled && !paused {
        (history.hotkey, history.trigger.double_tap_key())
    } else {
        (None, None)
    };
    keyboard::set_history_trigger(hotkey, double_tap, history.double_tap_ms);
    actions::set_history_paused(paused);
    actions::set_history_exclude_apps(history.exclude_apps.clone());
    actions::set_history_config(actions::HistoryConfig {
        record: history.enabled || assigned,
        max_items: history.max_items,
        keep: history.keep_after_exit,
        move_to_top: history.move_to_top,
        record_images: history.record_images,
        view: history_window::View {
            keep_open: history.keep_open,
            position: history.position,
            width: history.width,
            opacity: history.opacity,
            page_size: history.page_size,
            theme: history.theme,
        },
    });
}

/// 設定からキーリマップのキーと対象アプリを決めてフックへ渡し、使うキーを返す。
///
/// settings.json に使えないキーが書かれていた場合は、既定の Ctrl+B で動く。
fn configure_remap(settings: &config::Settings) -> remap_logic::Hotkey {
    let (hotkey, invalid) = remap_logic::Hotkey::from_setting(&settings.remap.hotkey);
    if let Some(why) = invalid {
        log::warn!(
            "settings.json のキー「{}」は使えないため {} で動きます: {why}",
            settings.remap.hotkey,
            hotkey.format()
        );
    }
    keyboard::configure(
        hotkey,
        remap_logic::effective_target_apps(&settings.remap.target_apps),
    );
    hotkey
}

/// フックスレッド本体。フックを設置し、メッセージループを回す。
fn hook_thread_main(id_tx: mpsc::Sender<Result<u32, String>>) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, TranslateMessage, MSG};

    unsafe {
        if let Err(e) = keyboard::install() {
            log::error!("キーボードフック設置失敗: {e}");
            let _ = id_tx.send(Err(format!("{e}")));
            return;
        }

        // このスレッドがメッセージループを持つので、スレッド ID を通知する。
        let _ = id_tx.send(Ok(GetCurrentThreadId()));
        log::info!("キーボードフック設置完了");

        // LL フックのコールバック配信のためにメッセージループを回す。
        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            // 0 = WM_QUIT で終了、-1 = エラー。どちらもループを抜ける。
            if ret.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // フック解除（リソースリーク防止）。
        keyboard::uninstall();
        log::info!("キーボードフック解除完了");
    }
}

/// 更新処理が実行中なら、完了するまで待ってから終了する。
///
/// [`update::install`] は実行ファイルをリネームで入れ替えている最中があるため、
/// その途中でプロセスを終了させると実行ファイルが壊れた状態になりかねない。
/// ただし通信が詰まるなどして戻ってこない場合に備え、上限（60 秒）を設けて
/// 無限に待ち続けることは避ける。
fn wait_for_update_to_finish() {
    const MAX_WAIT: Duration = Duration::from_secs(60);
    const POLL_INTERVAL: Duration = Duration::from_millis(200);

    update::begin_shutdown();
    // 利用者の返事を待っている間（「今すぐ更新しますか？」など）は、ファイルを入れ替えて
    // いないので待たずに終了する。
    if !update::is_running() || update::is_waiting_for_user() {
        return;
    }
    log::info!("更新処理が実行中のため、完了を待ってから終了します");

    let start = Instant::now();
    while update::is_running() && !update::is_waiting_for_user() && start.elapsed() < MAX_WAIT {
        thread::sleep(POLL_INTERVAL);
    }

    if update::is_running() {
        log::warn!(
            "更新処理の完了を待てなかったため（{}秒経過）、終了処理を続行します",
            MAX_WAIT.as_secs()
        );
    }
}

/// 指定スレッドへ WM_QUIT を送り、メッセージループを終了させる。
fn post_quit(thread_id: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
    unsafe {
        let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}
