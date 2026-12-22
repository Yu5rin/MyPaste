//! 設定画面の判断ロジック（Win32 非依存）。
//!
//! 誤りのまとめ方、使えない欄の値の決め方、履歴の欄に添える説明を決める。

/// 誤りをまとめて挙げるときに書く件数の上限（画面からはみ出さないように）。
const MAX_LISTED: usize = 6;

/// 入力の誤りの知らせ。`errors` は（タブの名前, 説明）を、画面の並びの順に入れたもの。
///
/// 1 件ならその説明だけ、2 件以上なら件数を添えて、タブの名前と一緒に並べる。
pub fn errors_text(errors: &[(&str, &str)]) -> String {
    if let [(_, message)] = errors {
        return message.to_string();
    }
    let mut text = format!("入力に誤りが {} 件あります。最初の欄から直してください。\n", errors.len());
    for (tab, message) in errors.iter().take(MAX_LISTED) {
        text.push_str(&format!("\n・［{tab}］{message}"));
    }
    if errors.len() > MAX_LISTED {
        text.push_str(&format!("\n・ほか {} 件", errors.len() - MAX_LISTED));
    }
    text
}

/// 欄から読んだ値を決める。使っていない欄（`used` が偽）は、誤りがあっても止めず、保存してある
/// 値 `saved` を使う（使えない欄へは移れないので、直しようがない）。
pub fn value_or_saved<T, E>(used: bool, saved: T, read: Result<T, E>) -> Result<T, E> {
    if used {
        read
    } else {
        Ok(read.unwrap_or(saved))
    }
}

/// 履歴のチェックの下に添える説明。`enabled` はチェックの状態、`assigned` は履歴の一覧を出す
/// キー割り当てがあるか（あれば、チェックが OFF でも記録する）、`mirrored` は「履歴の保存」のタブに
/// 置いた写しのほうか。
pub fn history_note(enabled: bool, assigned: bool, mirrored: bool) -> &'static str {
    match (enabled, assigned, mirrored) {
        (false, true, _) => "OFF でも、履歴の一覧を出すキー割り当てがあるので、記録しています。",
        (true, _, false) => "残す件数や、履歴に残さないアプリは、「履歴の保存」タブで決めます。",
        (true, _, true) => "「履歴の一覧」タブのチェックと同じ設定です。",
        (false, false, false) => "OFF の間、下の欄は使えません。",
        (false, false, true) => "「履歴の一覧」タブのチェックと同じ設定です。OFF の間、下の欄は使えません。",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_error_is_shown_as_is() {
        assert_eq!(errors_text(&[("値貼り付け", "キーを直してください。")]), "キーを直してください。");
    }

    #[test]
    fn several_errors_are_listed_with_the_tab_and_the_count() {
        let text = errors_text(&[("値貼り付け", "甲。"), ("履歴の保存", "乙。")]);
        assert!(text.starts_with("入力に誤りが 2 件あります。"));
        assert!(text.contains("\n・［値貼り付け］甲。\n・［履歴の保存］乙。"));
        assert!(!text.contains("ほか"));
    }

    #[test]
    fn too_many_errors_tell_how_many_are_left() {
        let errors = vec![("入力モード", "誤り。"); MAX_LISTED + 3];
        let text = errors_text(&errors);
        assert!(text.starts_with(&format!("入力に誤りが {} 件", MAX_LISTED + 3)));
        assert_eq!(text.matches("誤り。").count(), MAX_LISTED);
        assert!(text.ends_with("ほか 3 件"));
    }

    #[test]
    fn unused_fields_never_stop_saving_but_keep_valid_edits() {
        assert_eq!(value_or_saved(true, 1, Ok::<_, ()>(2)), Ok(2));
        assert_eq!(value_or_saved(true, 1, Err("誤り")), Err("誤り"));
        assert_eq!(value_or_saved(false, 1, Ok::<_, ()>(2)), Ok(2));
        assert_eq!(value_or_saved(false, 1, Err("誤り")), Ok(1));
    }

    #[test]
    fn history_note_tells_why_fields_are_usable_or_not() {
        for mirrored in [false, true] {
            assert!(history_note(false, false, mirrored).contains("使えません"));
            assert!(history_note(false, true, mirrored).contains("記録しています"));
            assert!(!history_note(true, false, mirrored).contains("OFF"));
            assert_eq!(history_note(true, true, mirrored), history_note(true, false, mirrored));
        }
    }
}
