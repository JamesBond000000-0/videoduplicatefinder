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
    // Settings window.
    "Search:",
    "Filter settings",
    "Clear",
    "Language",
    "General",
    "Comparison",
    "Filters",
    "Folders",
    "Advanced",
    "Results",
    "Quality",
    "Actions",
    "Compact rows",
    "Show delta",
    "(following the system theme)",
    "Visual fingerprint",
    "Comparison side",
    "Hash side",
    "Tolerance preset",
    "Similarity percent",
    "pHash quorum",
    "Duration tolerance",
    "Min duration difference",
    "Max duration difference",
    "Ignore black pixels",
    "Ignore white pixels",
    "Max sampling duration",
    "Rotated compare",
    "Mirror compare",
    "SSIM confirmation",
    "Partial clip detection",
    "Partial clip min ratio",
    "Partial clip similarity",
    "Partial clip requires visual match",
    "Partial clip visual threshold",
    "AI similarity",
    "AI similarity threshold",
    "AI partial detection",
    "AI partial hit percent",
    "Share of sampled positions that must pass in pHash mode",
    "Compare whole videos with the AI embedding model ({}) as an extra pair source",
    "Grayscale",
    "Perceptual hash (pHash)",
    "Average hash (aHash)",
    "Difference hash (dHash)",
    "Wavelet hash (wHash)",
    "None",
    "Strict",
    "Balanced",
    "Loose",
    "Minimum file size",
    "Maximum file size",
    "Include extensions",
    "Exclude extensions",
    "Include images",
    "Modified after",
    "Modified before",
    "Excluded folders",
    "Excluded patterns",
    "Included patterns",
    "Maximum depth",
    "Include hidden folders",
    "Follow symlinks",
    "Include symlinked files",
    "Isolate roots",
    "One file system",
    "Skip unreadable",
    "Skip read-only",
    "Allowed UIDs",
    "Allowed GIDs",
    "Thumbnails per video",
    "Scan threads",
    "Treat hardlinks as one",
    "Check broken media",
    "Exact all files",
    "Music tag threshold",
    "Music content threshold",
    "Music compare content",
    "Music duration tolerance",
    "Name similarity threshold",
    "Name size tolerance",
    "Thumbnail position",
    "Thumbnail cache limit",
    "Worker threads for scanning; the storage device can lower it",
    "Report hard links to the same file as one file instead of duplicates",
    "Fully decode every file to report broken media (slower)",
    "In exact mode compare every file, not only video extensions",
    "Folder states",
    "Originals folders",
    "Reference folders",
    "Folder path",
    "Add",
    "Normal",
    "Reference",
    "Excluded",
    "Set originals folders from the toolbar in the main window.",
    "Set reference folders from the toolbar in the main window.",
    "AI model input name",
    "AI model output name",
    "AI model input size",
    "AI model mean",
    "AI model std",
    "Force hardlink",
    "Ignored groups",
    "No ignored groups.",
    "Clear all",
    "Prune missing",
    // Database viewer.
    "Database",
    "Editing the cache does not move files on disk.",
    "Filter paths",
    "Refresh",
    "Relink to:",
    "New path",
    "Delete",
    "Relink to {}",
    "No cached files.",
    "Already in the cache: {}",
    "Enter the new path first.",
    "Relinked {} to {}",
    "Removed {} from the cache",
    "Pruned {} missing file(s)",
    "Cannot read the cache database: {}",
    "Cannot update the cache database: {}",
    "Use pHash",
    "Combine grayscale and pHash",
    "(set by Profile)",
    "Dupes only",
    "Filter: path contains",
    "Filter: path excludes",
    "Filter: minimum size",
    "Filter: maximum size",
    "Path contains",
    "Path excludes",
    "Minimum size",
    "Maximum size",
    "Quality order",
    "Keep strategy",
    "Resolution",
    "Bitrate",
    "Codec",
    "FPS",
    "Duration",
    "Date modified",
    "Up",
    "Down",
    "Rescan",
    "Undo last move",
    "Clear results filter",
    "Close settings",
    "Close",
    "Use YYYY-MM-DD",
    "Use three numbers",
    "Add entry",
    // Shortcut remapping.
    "Shortcuts",
    "Previous group",
    "Next group",
    "Keep group",
    "Request delete",
    "Undo selection",
    "Change",
    "Press a key…",
    "Escape cancels",
    // Results table.
    "Path",
    "Size",
    "Similarity",
    "Modified",
    "Duplicates ({})",
    "No near-duplicates found.",
    "Try another folder, or enable Partial clips.",
    "No duplicates to show.",
    "No files match the filter.",
    "Group",
    "Group {}",
    "Keep this copy; never move it",
    "KEEP",
    "BEST",
    "Best quality with the current quality order",
    "{} hardlink alias(es)",
    "⚙ Columns",
    "Show the difference to the keeper next to each value",
    "Hide each group's keeper row",
    "Filter:",
    "Contains",
    "Not",
    "Min",
    "Max",
    "Remove every filter",
    "text",
    "Remove this term",
    "Add a path {} term",
    "Limit by file size",
    "Sort by this column; click again to reverse",
    "Preview",
    "Metadata",
    "Not a duplicate",
    "sample(s)",
    "(not in the scan results)",
    "pair",
    "gray diff",
    "Replace with {} to keeper",
    "{} becomes a {} to {}",
    // Compare window.
    "Compare group {}",
    "Zoom",
    "Columns",
    "Show diff",
    "The diff is against the first file; hover a preview to peek.",
    "Preview failed",
    "Retry",
    "Loading…",
    "Side by side",
    "Single",
    "Swipe",
    "Stacked",
    "Diff sensitivity",
    "Previous",
    "Next",
    // Metadata window.
    "Kind",
    "Video",
    "Image",
    "Samples",
    "Too dark",
    "Yes",
    "No",
    "Audio fingerprint",
    "{} values",
    "Metadata group {}",
    "Property",
    "Metadata is not available for this group. Rescan the folder to reload it.",
    // Keeper row, shared by the toolbar and the settings window.
    "Keep",
    "Auto-apply",
    "Apply",
    "Best",
    "Smallest",
    "Oldest",
    "Newest",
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
            // Settings window.
            "Search:" => "検索:",
            "Filter settings" => "設定を絞り込む",
            "Clear" => "クリア",
            "Language" => "言語",
            "General" => "一般",
            "Comparison" => "比較",
            "Filters" => "フィルタ",
            "Folders" => "フォルダ",
            "Advanced" => "詳細",
            "Results" => "結果",
            "Quality" => "品質",
            "Actions" => "操作",
            "Compact rows" => "行を詰める",
            "Show delta" => "差分を表示",
            "(following the system theme)" => "(システムのテーマに従う)",
            "Visual fingerprint" => "視覚指紋",
            "Comparison side" => "比較グリッド",
            "Hash side" => "ハッシュグリッド",
            "Tolerance preset" => "許容度プリセット",
            "Similarity percent" => "類似度 (%)",
            "pHash quorum" => "pHash クォーラム",
            "Duration tolerance" => "再生時間の許容差",
            "Min duration difference" => "最小再生時間差",
            "Max duration difference" => "最大再生時間差",
            "Ignore black pixels" => "黒ピクセルを無視",
            "Ignore white pixels" => "白ピクセルを無視",
            "Max sampling duration" => "最大サンプリング時間",
            "Rotated compare" => "回転比較",
            "Mirror compare" => "ミラー比較",
            "SSIM confirmation" => "SSIM 確認",
            "Partial clip detection" => "部分クリップ検出",
            "Partial clip min ratio" => "部分クリップ最小比率",
            "Partial clip similarity" => "部分クリップ類似度",
            "Partial clip requires visual match" => "部分クリップに視覚一致を要求",
            "Partial clip visual threshold" => "部分クリップ視覚しきい値",
            "AI similarity" => "AI 類似度",
            "AI similarity threshold" => "AI 類似度しきい値",
            "AI partial detection" => "AI 部分検出",
            "AI partial hit percent" => "AI 部分一致率",
            "Share of sampled positions that must pass in pHash mode" => {
                "pHash モードで一致が必要なサンプル位置の割合"
            }
            "Compare whole videos with the AI embedding model ({}) as an extra pair source" => {
                "AI 埋め込みモデル ({}) で動画全体を比較し、追加のペア候補とします"
            }
            "Grayscale" => "グレースケール",
            "Perceptual hash (pHash)" => "知覚ハッシュ (pHash)",
            "Average hash (aHash)" => "平均ハッシュ (aHash)",
            "Difference hash (dHash)" => "差分ハッシュ (dHash)",
            "Wavelet hash (wHash)" => "ウェーブレットハッシュ (wHash)",
            "None" => "なし",
            "Strict" => "厳密",
            "Balanced" => "バランス",
            "Loose" => "緩め",
            "Minimum file size" => "最小ファイルサイズ",
            "Maximum file size" => "最大ファイルサイズ",
            "Include extensions" => "含める拡張子",
            "Exclude extensions" => "除外する拡張子",
            "Include images" => "画像を含める",
            "Modified after" => "更新日時が以降",
            "Modified before" => "更新日時が以前",
            "Excluded folders" => "除外フォルダ",
            "Excluded patterns" => "除外パターン",
            "Included patterns" => "含めるパターン",
            "Maximum depth" => "最大深さ",
            "Include hidden folders" => "隠しフォルダを含める",
            "Follow symlinks" => "シンボリックリンクをたどる",
            "Include symlinked files" => "シンボリックリンクのファイルを含める",
            "Isolate roots" => "ルートを分離",
            "One file system" => "同一ファイルシステムに限定",
            "Skip unreadable" => "読み取り不可をスキップ",
            "Skip read-only" => "読み取り専用をスキップ",
            "Allowed UIDs" => "許可する UID",
            "Allowed GIDs" => "許可する GID",
            "Thumbnails per video" => "動画ごとのサムネイル数",
            "Scan threads" => "スキャンスレッド数",
            "Treat hardlinks as one" => "ハードリンクを1つとみなす",
            "Check broken media" => "破損メディアを検査",
            "Exact all files" => "すべてのファイルを完全一致対象に",
            "Music tag threshold" => "音楽タグしきい値",
            "Music content threshold" => "音楽内容しきい値",
            "Music compare content" => "音楽を内容で比較",
            "Music duration tolerance" => "音楽の再生時間許容差",
            "Name similarity threshold" => "名前類似度しきい値",
            "Name size tolerance" => "名前サイズ許容差",
            "Thumbnail position" => "サムネイル位置",
            "Thumbnail cache limit" => "サムネイルキャッシュ上限",
            "Worker threads for scanning; the storage device can lower it" => {
                "スキャン用のワーカースレッド数。ストレージに応じて引き下げられます"
            }
            "Report hard links to the same file as one file instead of duplicates" => {
                "同じファイルへのハードリンクを重複ではなく1ファイルとして扱います"
            }
            "Fully decode every file to report broken media (slower)" => {
                "全ファイルを完全にデコードして破損メディアを報告します (低速)"
            }
            "In exact mode compare every file, not only video extensions" => {
                "完全一致モードで動画拡張子だけでなく全ファイルを比較します"
            }
            "Folder states" => "フォルダの状態",
            "Originals folders" => "オリジナルフォルダ",
            "Reference folders" => "参照フォルダ",
            "Folder path" => "フォルダパス",
            "Add" => "追加",
            "Normal" => "通常",
            "Reference" => "参照",
            "Excluded" => "除外",
            "Set originals folders from the toolbar in the main window." => {
                "オリジナルフォルダはメイン画面のツールバーから設定してください。"
            }
            "Set reference folders from the toolbar in the main window." => {
                "参照フォルダはメイン画面のツールバーから設定してください。"
            }
            "AI model input name" => "AI モデル入力名",
            "AI model output name" => "AI モデル出力名",
            "AI model input size" => "AI モデル入力サイズ",
            "AI model mean" => "AI モデル平均",
            "AI model std" => "AI モデル標準偏差",
            "Force hardlink" => "ハードリンクを強制",
            "Ignored groups" => "無視したグループ",
            "No ignored groups." => "無視したグループはありません。",
            "Clear all" => "すべてクリア",
            "Prune missing" => "見つからない項目を削除",
            // Database viewer.
            "Database" => "データベース",
            "Editing the cache does not move files on disk." => {
                "キャッシュを編集してもディスク上のファイルは移動しません。"
            }
            "Filter paths" => "パスを絞り込む",
            "Refresh" => "更新",
            "Relink to:" => "再リンク先:",
            "New path" => "新しいパス",
            "Delete" => "削除",
            "Relink to {}" => "{} に再リンク",
            "No cached files." => "キャッシュされたファイルはありません。",
            "Already in the cache: {}" => "既にキャッシュにあります: {}",
            "Enter the new path first." => "先に新しいパスを入力してください。",
            "Relinked {} to {}" => "{} を {} に再リンクしました",
            "Removed {} from the cache" => "{} をキャッシュから削除しました",
            "Pruned {} missing file(s)" => "見つからないファイルを {} 個削除しました",
            "Cannot read the cache database: {}" => {
                "キャッシュデータベースを読み込めません: {}"
            }
            "Cannot update the cache database: {}" => {
                "キャッシュデータベースを更新できません: {}"
            }
            "Use pHash" => "pHash を使用",
            "Combine grayscale and pHash" => "グレースケールと pHash を併用",
            "(set by Profile)" => "(プロファイルで設定)",
            "Dupes only" => "重複のみ",
            "Filter: path contains" => "フィルタ: パスを含む",
            "Filter: path excludes" => "フィルタ: パスを除外",
            "Filter: minimum size" => "フィルタ: 最小サイズ",
            "Filter: maximum size" => "フィルタ: 最大サイズ",
            "Path contains" => "パスを含む",
            "Path excludes" => "パスを除外",
            "Minimum size" => "最小サイズ",
            "Maximum size" => "最大サイズ",
            "Quality order" => "品質の優先順位",
            "Keep strategy" => "保持戦略",
            "Resolution" => "解像度",
            "Bitrate" => "ビットレート",
            "Codec" => "コーデック",
            "Duration" => "再生時間",
            "Date modified" => "更新日時",
            "Up" => "上へ",
            "Down" => "下へ",
            "Rescan" => "再スキャン",
            "Undo last move" => "直前の移動を元に戻す",
            "Clear results filter" => "結果フィルタをクリア",
            "Close settings" => "設定を閉じる",
            "Close" => "閉じる",
            "Use YYYY-MM-DD" => "YYYY-MM-DD 形式で入力してください",
            "Use three numbers" => "数値を3つ入力してください",
            "Add entry" => "項目を追加",
            // Shortcut remapping.
            "Shortcuts" => "ショートカット",
            "Previous group" => "前のグループ",
            "Next group" => "次のグループ",
            "Keep group" => "グループを保持",
            "Request delete" => "削除を要求",
            "Undo selection" => "選択を元に戻す",
            "Change" => "変更",
            "Press a key…" => "キーを押してください…",
            "Escape cancels" => "Escape でキャンセル",
            // Keeper row.
            "Keep" => "保持",
            "Auto-apply" => "自動適用",
            "Apply" => "適用",
            "Best" => "最高品質",
            "Smallest" => "最小サイズ",
            "Oldest" => "最古",
            "Newest" => "最新",
            // Results table.
            "Path" => "パス",
            "Size" => "サイズ",
            "Similarity" => "類似度",
            "Modified" => "更新日時",
            "Duplicates ({})" => "重複 ({})",
            "No near-duplicates found." => "類似した重複は見つかりませんでした。",
            "Try another folder, or enable Partial clips." => {
                "別のフォルダを試すか、部分クリップを有効にしてください。"
            }
            "No duplicates to show." => "表示する重複はありません。",
            "No files match the filter." => "フィルタに一致するファイルはありません。",
            "Group" => "グループ",
            "Group {}" => "グループ {}",
            "Keep this copy; never move it" => "このコピーを保持します。移動はしません",
            "KEEP" => "保持",
            "BEST" => "最良",
            "Best quality with the current quality order" => {
                "現在の品質順序で最高品質"
            }
            "{} hardlink alias(es)" => "{} 個のハードリンク別名",
            "⚙ Columns" => "⚙ 列",
            "Show the difference to the keeper next to each value" => {
                "保持ファイルとの差分を各値の隣に表示"
            }
            "Hide each group's keeper row" => "各グループの保持行を非表示",
            "Filter:" => "フィルタ:",
            "Contains" => "含む",
            "Not" => "除外",
            "Min" => "最小",
            "Max" => "最大",
            "Remove every filter" => "すべてのフィルタを削除",
            "text" => "テキスト",
            "Remove this term" => "この条件を削除",
            "Add a path {} term" => "パスの {} 条件を追加",
            "Limit by file size" => "ファイルサイズで制限",
            "Sort by this column; click again to reverse" => {
                "この列で並べ替え。もう一度クリックで逆順"
            }
            "Preview" => "プレビュー",
            "Metadata" => "メタデータ",
            "Not a duplicate" => "重複ではない",
            "sample(s)" => "サンプル",
            "(not in the scan results)" => "(スキャン結果にありません)",
            "pair" => "ペア",
            "gray diff" => "グレー差分",
            "Replace with {} to keeper" => "{} で保持ファイルに置き換え",
            "{} becomes a {} to {}" => "{} は {} で {} にリンクされます",
            // Compare window.
            "Compare group {}" => "グループ {} を比較",
            "Zoom" => "ズーム",
            "Columns" => "列",
            "Show diff" => "差分を表示",
            "The diff is against the first file; hover a preview to peek." => {
                "差分は最初のファイルとの比較です。プレビューにホバーすると確認できます。"
            }
            "Preview failed" => "プレビューに失敗しました",
            "Retry" => "再試行",
            "Loading…" => "読み込み中…",
            "Side by side" => "並べて表示",
            "Single" => "1本表示",
            "Swipe" => "スワイプ",
            "Stacked" => "縦並び",
            "Diff sensitivity" => "差分の感度",
            "Previous" => "前へ",
            "Next" => "次へ",
            // Metadata window.
            "Kind" => "種類",
            "Video" => "動画",
            "Image" => "画像",
            "Samples" => "サンプル",
            "Too dark" => "暗すぎ",
            "Yes" => "はい",
            "No" => "いいえ",
            "Audio fingerprint" => "音声指紋",
            "{} values" => "{} 個の値",
            "Metadata group {}" => "グループ {} のメタデータ",
            "Property" => "項目",
            "Metadata is not available for this group. Rescan the folder to reload it." => {
                "このグループのメタデータは利用できません。フォルダを再スキャンして読み込んでください。"
            }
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
    fn column_labels_follow_the_language() {
        use crate::results_view::Column;

        assert_eq!(Column::Path.label(Lang::English), "Path");
        assert_eq!(Column::Path.label(Lang::Japanese), "パス");
    }

    #[test]
    fn japanese_row_titles_are_searchable() {
        let title = tr(Lang::Japanese, "Scan threads");
        assert_ne!(
            title, "Scan threads",
            "Scan threads has no Japanese title yet"
        );
        assert!(crate::settings_ui::matches_search(title, title));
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
