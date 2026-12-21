//! Translations and CJK font loading for the GUI.
//!
//! English strings are the catalog keys: [`tr`] maps them to the chosen
//! language and unknown strings fall back to English, so a missing
//! translation is never a crash. [`KEYS`] lists every string the GUI passes
//! through [`tr`]; the coverage test below fails when one has no Japanese
//! translation.

use std::path::PathBuf;

use eframe::egui;

use videoduplicate::text::Lang;

/// Every user-visible string the GUI translates. Only the coverage test and
/// later screen tasks read it, so a plain build sees no use.
#[allow(dead_code)]
pub const KEYS: &[&str] = &[
    // Toolbar.
    "Folder:",
    "Scan",
    "Cancel",
    "Pause",
    "Resume",
    "Profile",
    "Exact and near",
    "Perceptual hash",
    "Combined",
    "With partial clips",
    "Dark mode",
    "Settings",
    "Preset",
    "(none)",
    "Preset name",
    "Apply preset",
    "Save preset",
    "Delete preset",
    // Scan stages, shown in the progress bar.
    "Scanning",
    "PDQ",
    "AI matching",
    "Partial matching",
    "Comparing",
    // Reference and originals folders.
    "Reference folder:",
    "Reference folders:",
    "Folder with master copies",
    "Add reference folder",
    "Enter a folder path first, and wait for the scan to finish",
    "Already a reference folder: {}",
    "No reference folders: every pair is compared.",
    "Remove",
    "Wait for the scan to finish",
    "Originals folder:",
    "Originals folders:",
    "Folder with the original copies",
    "Add originals folder",
    "Already an originals folder: {}",
    "No originals folders: the best-quality member is the keeper.",
    // Cleanup row.
    "Cleanup:",
    "Move to .duplicates",
    "Recycle bin",
    "Delete permanently",
    "Move to folder",
    "Copy to folder",
    "Rename in place",
    "Preview plan",
    "Select at least one file, and wait for the scan to finish",
    "Show what the cleanup would do to the selected files",
    "Move selected to .duplicates",
    "Select all but keeper",
    "Select every copy except the keeper of each group",
    "Undo",
    "Dismiss",
    // Session and export rows.
    "Session:",
    "Save session",
    "Load session",
    "Export:",
    "Export JSON",
    "Export CSV",
    "Run a scan with results first",
    // Move confirmation window.
    "Move to quarantine?",
    "the {} folder of each root",
    "Move {} to {}?",
    "The files are kept on disk and this can be undone.",
    "Move files",
    // Link replacement window.
    "Replace with {}?",
    "hardlink",
    "symlink",
    "reflink",
    "{} will be replaced by a {} to {}.",
    "The duplicate's own copy of the data is removed. This cannot be undone here.",
    "Replace file",
    // Partial clips and broken media sections.
    "Partial clips ({})",
    "No partial clips found in this folder.",
    "Source: {}",
    "  {}  offset {}s  similarity {}%",
    "Broken media ({})",
    "No broken media found in this folder.",
    // Cleanup plan window.
    "Cleanup plan",
    "Nothing to do: every group keeps at least one file.",
    "{} file(s), {} reclaimable",
    "Run these {} action(s)?",
    "Permanently delete these files (cannot be undone)",
    "Confirm",
    "Back",
    "Execute",
    // Status line.
    "Ready",
    "Enter at least one folder path.",
    "Not a folder: {}. Choose a folder that exists.",
    "Scanning...",
    "Scan worker stopped unexpectedly. Press Scan to retry.",
    "Scan cancelled",
    "file",
    "files",
    "group",
    "groups",
    "duplicate group",
    "duplicate groups",
    "partial clip group",
    "partial clip groups",
    "{}, {}, {}",
    "Nothing to move: every group keeps at least one file.",
    "{} moved file(s) could not be recorded for undo",
    "audit log: {}",
    "Moved {} to .duplicates",
    "Moved {}; problems: {}",
    "The cleanup plan changed since the preview; preview again.",
    "{} action(s) done, {} reclaimed",
    "; problems: {}",
    "Report written to {}",
    "Cannot write {}: {}",
    "Move undone",
    "Undo problems: {}",
    "Session saved to {}",
    "Cannot save session: {}. Check that the folder exists and is writable.",
    "Loaded {} from {}",
    "Cannot load session: {}. Check the path and that the file is valid JSON.",
    "Refusing to replace {} with a {}: it is inside an originals folder.{}",
    " Enable force hardlink to override.",
    "{} is now a {} to {}{}",
    "; rescanning...",
    "Replace with {} failed for {}: {}.{}",
    " Nothing was changed.",
    "Ignored {}",
    "Cannot open cache: {}. Check the database path.",
    "Cannot update ignored groups: {}",
    "Cannot open the cache database: {}. Check that the file is writable.",
    "Scan failed: {}. Check the folder and try again.",
    "PDQ scan failed: {}",
    "PDQ skipped {} (first: {}: {})",
    "AI similarity is not used with the PDQ fingerprint",
    "AI similarity skipped: {}",
    "Cannot save settings: {}",
    "Previous settings backed up to {}",
];

/// The translation of `english` for `lang`; untranslated strings stay English.
pub fn tr(lang: Lang, english: &'static str) -> &'static str {
    match lang {
        Lang::English => english,
        Lang::Japanese => match english {
            // Toolbar.
            "Folder:" => "フォルダ:",
            "Scan" => "スキャン",
            "Cancel" => "キャンセル",
            "Pause" => "一時停止",
            "Resume" => "再開",
            "Profile" => "プロファイル",
            "Exact and near" => "完全一致と類似",
            "Perceptual hash" => "知覚ハッシュ",
            "Combined" => "組み合わせ",
            "With partial clips" => "部分クリップを含む",
            "Dark mode" => "ダークモード",
            "Settings" => "設定",
            "Preset" => "プリセット",
            "(none)" => "(なし)",
            "Preset name" => "プリセット名",
            "Apply preset" => "プリセットを適用",
            "Save preset" => "プリセットを保存",
            "Delete preset" => "プリセットを削除",
            // Scan stages.
            "Scanning" => "スキャン中",
            "AI matching" => "AI 照合",
            "Partial matching" => "部分照合",
            "Comparing" => "比較中",
            // Reference and originals folders.
            "Reference folder:" => "参照フォルダ:",
            "Reference folders:" => "参照フォルダ:",
            "Folder with master copies" => "マスターコピーのあるフォルダ",
            "Add reference folder" => "参照フォルダを追加",
            "Enter a folder path first, and wait for the scan to finish" => {
                "先にフォルダパスを入力し、スキャンの完了を待ってください"
            }
            "Already a reference folder: {}" => "既に参照フォルダです: {}",
            "No reference folders: every pair is compared." => {
                "参照フォルダはありません: すべてのペアを比較します。"
            }
            "Remove" => "削除",
            "Wait for the scan to finish" => "スキャンの完了を待ってください",
            "Originals folder:" => "オリジナルフォルダ:",
            "Originals folders:" => "オリジナルフォルダ:",
            "Folder with the original copies" => "オリジナルコピーのあるフォルダ",
            "Add originals folder" => "オリジナルフォルダを追加",
            "Already an originals folder: {}" => "既にオリジナルフォルダです: {}",
            "No originals folders: the best-quality member is the keeper." => {
                "オリジナルフォルダはありません: 最高品質のメンバーを保持します。"
            }
            // Cleanup row.
            "Cleanup:" => "クリーンアップ:",
            "Move to .duplicates" => ".duplicates へ移動",
            "Recycle bin" => "ごみ箱",
            "Delete permanently" => "完全に削除",
            "Move to folder" => "フォルダへ移動",
            "Copy to folder" => "フォルダへコピー",
            "Rename in place" => "その場で名前変更",
            "Preview plan" => "計画をプレビュー",
            "Select at least one file, and wait for the scan to finish" => {
                "少なくとも1つのファイルを選択し、スキャンの完了を待ってください"
            }
            "Show what the cleanup would do to the selected files" => {
                "選択したファイルにクリーンアップが行う内容を表示します"
            }
            "Move selected to .duplicates" => "選択項目を .duplicates へ移動",
            "Select all but keeper" => "保持ファイル以外をすべて選択",
            "Select every copy except the keeper of each group" => {
                "各グループの保持ファイル以外のコピーをすべて選択"
            }
            "Undo" => "元に戻す",
            "Dismiss" => "閉じる",
            // Session and export rows.
            "Session:" => "セッション:",
            "Save session" => "セッションを保存",
            "Load session" => "セッションを読み込み",
            "Export:" => "エクスポート:",
            "Export JSON" => "JSON をエクスポート",
            "Export CSV" => "CSV をエクスポート",
            "Run a scan with results first" => "先に結果のあるスキャンを実行してください",
            // Move confirmation window.
            "Move to quarantine?" => "隔離フォルダへ移動しますか？",
            "the {} folder of each root" => "各ルートの {} フォルダ",
            "Move {} to {}?" => "{} を {} へ移動しますか？",
            "The files are kept on disk and this can be undone." => {
                "ファイルはディスク上に残り、この操作は元に戻せます。"
            }
            "Move files" => "ファイルを移動",
            // Link replacement window.
            "Replace with {}?" => "{} で置き換えますか？",
            "hardlink" => "ハードリンク",
            "symlink" => "シンボリックリンク",
            "reflink" => "リフリンク",
            "{} will be replaced by a {} to {}." => "{} は {} で {} に置き換えられます。",
            "The duplicate's own copy of the data is removed. This cannot be undone here." => {
                "重複ファイル自身のデータコピーは削除されます。ここでは元に戻せません。"
            }
            "Replace file" => "ファイルを置き換え",
            // Partial clips and broken media sections.
            "Partial clips ({})" => "部分クリップ ({})",
            "No partial clips found in this folder." => {
                "このフォルダに部分クリップは見つかりませんでした。"
            }
            "Source: {}" => "ソース: {}",
            "  {}  offset {}s  similarity {}%" => "  {}  オフセット {}秒  類似度 {}%",
            "Broken media ({})" => "破損メディア ({})",
            "No broken media found in this folder." => {
                "このフォルダに破損メディアは見つかりませんでした。"
            }
            // Cleanup plan window.
            "Cleanup plan" => "クリーンアップ計画",
            "Nothing to do: every group keeps at least one file." => {
                "実行する内容はありません: 各グループは少なくとも1つのファイルを保持します。"
            }
            "{} file(s), {} reclaimable" => "{} ファイル、{} 解放可能",
            "Run these {} action(s)?" => "これらの {} 個の操作を実行しますか？",
            "Permanently delete these files (cannot be undone)" => {
                "これらのファイルを完全に削除します (元に戻せません)"
            }
            "Confirm" => "確認",
            "Back" => "戻る",
            "Execute" => "実行",
            // Status line.
            "Ready" => "準備完了",
            "Enter at least one folder path." => "フォルダパスを1つ以上入力してください。",
            "Not a folder: {}. Choose a folder that exists." => {
                "フォルダではありません: {}。存在するフォルダを選択してください。"
            }
            "Scanning..." => "スキャン中...",
            "Scan worker stopped unexpectedly. Press Scan to retry." => {
                "スキャン処理が予期せず停止しました。スキャンを押して再試行してください。"
            }
            "Scan cancelled" => "スキャンをキャンセルしました",
            "file" => "ファイル",
            "files" => "ファイル",
            "group" => "グループ",
            "groups" => "グループ",
            "duplicate group" => "重複グループ",
            "duplicate groups" => "重複グループ",
            "partial clip group" => "部分クリップグループ",
            "partial clip groups" => "部分クリップグループ",
            "{}, {}, {}" => "{}、{}、{}",
            "Nothing to move: every group keeps at least one file." => {
                "移動する内容はありません: 各グループは少なくとも1つのファイルを保持します。"
            }
            "{} moved file(s) could not be recorded for undo" => {
                "{} 個の移動ファイルを元に戻すために記録できませんでした"
            }
            "audit log: {}" => "監査ログ: {}",
            "Moved {} to .duplicates" => "{} を .duplicates へ移動しました",
            "Moved {}; problems: {}" => "{} を移動しました。問題: {}",
            "The cleanup plan changed since the preview; preview again." => {
                "プレビュー後にクリーンアップ計画が変更されました。もう一度プレビューしてください。"
            }
            "{} action(s) done, {} reclaimed" => "{} 個の操作を完了、{} を解放しました",
            "; problems: {}" => "。問題: {}",
            "Report written to {}" => "レポートを {} に書き込みました",
            "Cannot write {}: {}" => "{} に書き込めません: {}",
            "Move undone" => "移動を元に戻しました",
            "Undo problems: {}" => "元に戻す際の問題: {}",
            "Session saved to {}" => "セッションを {} に保存しました",
            "Cannot save session: {}. Check that the folder exists and is writable." => {
                "セッションを保存できません: {}。フォルダが存在し、書き込み可能か確認してください。"
            }
            "Loaded {} from {}" => "{} を {} から読み込みました",
            "Cannot load session: {}. Check the path and that the file is valid JSON." => {
                "セッションを読み込めません: {}。パスとファイルが有効な JSON か確認してください。"
            }
            "Refusing to replace {} with a {}: it is inside an originals folder.{}" => {
                "{} を {} で置き換えることを拒否しました: オリジナルフォルダ内です。{}"
            }
            " Enable force hardlink to override." => {
                "強制ハードリンクを有効にすると上書きできます。"
            }
            "{} is now a {} to {}{}" => "{} は {} で {} にリンクされました{}",
            "; rescanning..." => "; 再スキャン中...",
            "Replace with {} failed for {}: {}.{}" => "{} での置き換えに失敗しました ({}): {}。{}",
            " Nothing was changed." => " 変更はありませんでした。",
            "Ignored {}" => "{} を無視しました",
            "Cannot open cache: {}. Check the database path." => {
                "キャッシュを開けません: {}。データベースのパスを確認してください。"
            }
            "Cannot update ignored groups: {}" => "無視グループを更新できません: {}",
            "Cannot open the cache database: {}. Check that the file is writable." => {
                "キャッシュデータベースを開けません: {}。ファイルが書き込み可能か確認してください。"
            }
            "Scan failed: {}. Check the folder and try again." => {
                "スキャンに失敗しました: {}。フォルダを確認してもう一度試してください。"
            }
            "PDQ scan failed: {}" => "PDQ スキャンに失敗しました: {}",
            "PDQ skipped {} (first: {}: {})" => "PDQ をスキップ {} (最初: {}: {})",
            "AI similarity is not used with the PDQ fingerprint" => {
                "AI 類似度は PDQ 指紋では使用されません"
            }
            "AI similarity skipped: {}" => "AI 類似度をスキップ: {}",
            "Cannot save settings: {}" => "設定を保存できません: {}",
            "Previous settings backed up to {}" => "以前の設定を {} にバックアップしました",
            other => other,
        },
    }
}

/// Fills each `{}` in `template` with the next argument, in order. Arguments
/// are inserted verbatim and never scanned again, so a path containing braces
/// cannot swallow a later placeholder.
pub fn fill(template: &str, args: &[&str]) -> String {
    let mut filled = String::new();
    let mut rest = template;
    for arg in args {
        match rest.split_once("{}") {
            Some((before, after)) => {
                filled.push_str(before);
                filled.push_str(arg);
                rest = after;
            }
            None => break,
        }
    }
    filled.push_str(rest);
    filled
}

/// Font files that carry Japanese glyphs, best first, for the current OS.
/// Paths are listed whether or not they exist: [`install_cjk_font`] picks the
/// first one that does.
pub fn cjk_font_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];
    #[cfg(target_os = "linux")]
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
    ];
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &[
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
    ];
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    const CANDIDATES: &[&str] = &[];

    CANDIDATES.iter().map(PathBuf::from).collect()
}

/// Loads the first available CJK font into `ctx` as a fallback after the
/// default fonts, so Latin text keeps its look and Japanese stops rendering
/// as tofu. Returns the font path, or `None` when the OS has none: the UI
/// then stays English and fully usable.
pub fn install_cjk_font(ctx: &egui::Context) -> Option<PathBuf> {
    let path = cjk_font_candidates()
        .into_iter()
        .find(|candidate| candidate.is_file())?;
    let bytes = std::fs::read(&path).ok()?;
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".to_owned(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(fonts_in_family) = fonts.families.get_mut(&family) {
            fonts_in_family.push("cjk".to_owned());
        }
    }
    ctx.set_fonts(fonts);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_identity_and_every_key_has_a_japanese_translation() {
        // Strings that are intentionally identical in both languages.
        const IDENTICAL: &[&str] = &["FPS", "PDQ", "SSIM", "GPU"];
        for &key in KEYS {
            assert_eq!(tr(Lang::English, key), key);
            if !IDENTICAL.contains(&key) {
                assert_ne!(tr(Lang::Japanese, key), key, "missing Japanese for {key:?}");
            }
            assert_eq!(
                key.matches("{}").count(),
                tr(Lang::Japanese, key).matches("{}").count(),
                "placeholder count differs for {key:?}"
            );
        }
    }

    #[test]
    fn unknown_strings_fall_back_to_english() {
        assert_eq!(tr(Lang::Japanese, "not a key"), "not a key");
    }

    #[test]
    fn cjk_font_candidates_are_listed_on_every_platform() {
        assert!(!cjk_font_candidates().is_empty());
    }

    #[test]
    fn fill_replaces_placeholders_in_order() {
        assert_eq!(fill("{} of {}", &["a", "b"]), "a of b");
        assert_eq!(fill("{}", &["a", "b"]), "a", "extra arguments are ignored");
        assert_eq!(fill("no placeholders", &["a"]), "no placeholders");
        // Braces inside an argument are never treated as placeholders again.
        assert_eq!(fill("{} then {}", &["{}", "b"]), "{} then b");
    }
}
