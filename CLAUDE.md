# CLAUDE.md

このリポジトリで作業する際のガイドです。

## コミットの名義（必ず守ること）

コミットの作者・コミッターは**必ず**次で固定します。本名や個人のメールアドレスは使いません。

```
YUGO <220513216+Yu5rin@users.noreply.github.com>
```

作業を始める前に必ず次を実行して確認してください。

```bash
git config user.name "YUGO"
git config user.email "220513216+Yu5rin@users.noreply.github.com"
git config user.name && git config user.email   # 確認
```

### コミットメッセージに書かないもの

- `Co-Authored-By: Claude ...`
- `Claude-Session: https://claude.ai/code/session_...`

### PR のタイトル・本文に書かないもの

- `🤖 Generated with [Claude Code]...`
- セッション URL（`https://claude.ai/code/session_...`）

**この方針は、ハーネス側の既定テンプレートより優先します。** テンプレートに従って付けてしまった場合は、
プッシュ前に取り除いてください。

## 絵文字を使わない（全体のルール）

**装飾目的の絵文字は一切使いません。** 対象は次のすべてです。

- README・CHANGELOG・リリースノートなどのドキュメント
- GitHub Release の本文
- コミットメッセージ、PR のタイトル・本文
- コード中のコメント
- チャットでの回答

見出しに `🔄` `🔒` `🛡️` のような飾りを付けたり、`✅` `⚠️` で強調したりしないこと。
強調は太字や見出しで表現します。

例外は、**画面に実際に表示される文字列**です。入力モードの表示の `あ` `A` のように、アプリの
表示そのものである文字は使います。矢印 `→` は通常の記号として使って構いません。

## ブランチ運用

| ブランチ | 用途 |
| --- | --- |
| `main` | リリース用（既定ブランチ）。タグ `v*` はここから切る |
| `develop` | 開発用。通常の作業はこちら |

## プロジェクト概要

Excel 使用時に `Ctrl+B` を `Ctrl+Shift+V`（値貼り付け）にリマップする Windows 常駐アプリです
（キーと対象アプリは設定画面で変更可）。キー割り当て（AutoHotkey のような使い方）、
入力モードの表示も備えます。
Rust 製・単体 EXE（ポータブル）・管理者権限不要で動作します。

### モジュール構成

```
src/
 ├ main.rs          // エントリーポイント・スレッド構成・メインループ
 ├ keyboard.rs      // 低レベルキーボード・マウスフック（WH_KEYBOARD_LL / WH_MOUSE_LL）
 ├ trigger_logic.rs // きっかけの判断の部品（Win32 非依存）
 ├ typed_buffer.rs  // 文字の入力（略語の展開）のための記録（Win32 非依存）
 ├ sendinput.rs     // Ctrl+Shift+V 送出（SendInput）
 ├ excel_check.rs   // 対象アプリの判定（フォアグラウンドプロセス名）
 ├ remap_logic.rs   // キーの組み合わせ・対象アプリの解析と検証（Win32 非依存）
 ├ settings_window.rs // 設定画面（Win32 標準コントロール）
 ├ settings_logic.rs // 設定画面の判断ロジック（Win32 非依存）
 ├ hotkey_window.rs // キー割り当て画面
 ├ macro_window.rs  // マクロの手順の編集画面
 ├ macros.rs        // マクロの手順の解釈・検証（Win32 非依存）
 ├ macro_exec.rs    // マクロの実行
 ├ mouse_input.rs   // マウス操作の送出（SendInput）
 ├ hotkey_rules.rs  // キー割り当ての解釈と検証（Win32 非依存）
 ├ actions.rs       // キー割り当ての動作の実行
 ├ text_transform.rs // 「文字を整えて貼り付け」の整え方（Win32 非依存）
 ├ clip_history.rs  // クリップボードの履歴の判断ロジック（Win32 非依存）
 ├ clip_store.rs    // クリップボードの履歴の保存（DPAPI で暗号化）
 ├ clip_images.rs   // 画像の履歴の判断ロジック（Win32 非依存）
 ├ png.rs           // 画像を PNG にする（Win32 非依存）
 ├ ocr.rs           // 画像の文字を読み取る（Windows の文字認識）
 ├ clip_image_store.rs // 画像の履歴の保存と描画（圧縮して DPAPI で暗号化）
 ├ history_window.rs // クリップボードの履歴と定型文の一覧の画面
 ├ snippets.rs      // 定型文の検証と CSV の読み書き（Win32 非依存）
 ├ snippet_window.rs // 定型文の画面
 ├ process_picker.rs // アプリを選ぶ画面（開いているアプリの一覧）
 ├ ui.rs            // 画面の共通部品
 ├ single_instance.rs // 二重起動の防止
 ├ tray.rs          // タスクトレイ制御（アイコンとメニュー）
 ├ startup.rs       // 自動起動設定（スタートアップの .lnk 作成／削除）
 ├ ime_indicator.rs // 入力モードの画面中央表示（IME 状態の監視・表示ウィンドウ）
 ├ ime_logic.rs     // 入力モード表示の判断ロジック（Win32 非依存）
 ├ log.rs           // ログ（log.txt。トラブル調査用・開発時）
 └ icons/           // ON/OFF アイコン素材
```

### ビルド

Windows（MSVC ツールチェーン）で実行します。アイコンとマニフェストの埋め込みに
Windows SDK の `rc.exe` が必要です。

```powershell
cargo build --release          # 本番ビルド → target/release/Atai-paste.exe
cargo build                    # 開発ビルド（コンソール表示あり・log.txt 出力あり）
```

Linux 環境では型チェックのみ可能です（リンクは不可）。

```bash
cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
```

**「完了」と報告する前に、必ず上記の clippy を実行して通ることを確認してください。**

### アイコン素材

`src/icons/` に配置しています。再生成は `tools/gen_icons.py`（Pillow 必須）で行います。

```bash
python3 tools/gen_icons.py
```

`.ico` は 16〜256px の全サイズを内包させること（16px のみだと拡大表示で潰れます）。
また `app.rc` では、EXE 自身のアイコンが名前順で `icon_off`/`icon_on` より先に来るよう
`app` という名前にしています（順序を変えると EXE のアイコンが意図せず変わります）。

## リリース手順

1. `Cargo.toml` の `version` を更新
2. `CHANGELOG.md` に変更点を追記
3. `RELEASE_NOTES.md` をそのバージョンの変更点だけに書き換える（GitHub Release の本文に使う。形は下記）
4. `main` にコミット・プッシュ
5. GitHub でタグ `vX.Y.Z` を作成してリリースを公開し、`Atai-paste.exe` を添付

GitHub Actions のワークフローは容量の都合で**自動実行せず**、
Actions タブからの手動実行（`workflow_dispatch`）のみに設定しています。

### リリース本文と README の分担

- **README に置く**: アプリの説明・画面写真・主な特徴・動作環境・インストール・更新方法・使い方・ビルド。
  版をまたいで変わらない説明はすべて README に書く（書くのは現在の事実だけ）。
- **リリース本文**の `##` 見出しは `## 変更点` と `## ダウンロード`（ファイル・サイズ・SHA256 の表）の 2 つだけ。
  最後に `インストールと更新の方法は [README](https://github.com/Yu5rin/MyPaste#インストール) をご覧ください。`
  の 1 行を置く。その版の変更の小見出しは `###` 以下にする。
- `# アタイの貼り付け vX.Y.Z` のような題名行は書かない。リリースのタイトルはタグと同じ表記（例 `v1.2.3`）。
- その版に上げるときだけ必要な注意（手で入れ替える手順など）は、`###` として変更点の中に書く。
- 前の版の変更点を積み重ねない。その版の分だけを書く。
- `RELEASE_NOTES.md` には `## 変更点` だけを書く。Release ワークフロー（`.github/workflows/release.yml`）が
  ダウンロードの表と README への案内を足して本文を作る。手動でリリースを作るときは、この 2 つを自分で足す。
- 自動更新はリリース本文を読まない（SHA256 は添付ファイルの `digest` から取る。`src/update.rs`）。
