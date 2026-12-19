# 走査フィルタ拡張 設計

日付: 2026-12-18
状態: 実装済み(2026-12-18、タスク1〜4)
関連: `docs/superpowers/specs/2026-12-18-detection-algorithms-design.md`, `docs/IMPLEMENTATION-LIST.md`

## 1. 意図

複数ルート、gitignore相当のパターン、stdinのファイルリスト、シンボリックリンク方針、one-file-system、
日付/拡張子/読み取り不可フィルタを追加し、走査段階でユーザーの意図を表現できるようにする。
マルチルートは **単純結合(a)** を基盤に、**originals 保護(b)** を任意で足す(ユーザー承認済み)。

## 2. ゴール / 非ゴール / 反ゴール

### ゴール
- `walk_roots(roots: &[PathBuf], config) -> WalkOutcome` によるマルチルート走査(既存 `walk_files` はラッパー)
- gitignore相当のパターンエンジン(`!` 否定、先頭 `/` アンカー、末尾 `/` ディレクトリ限定、`*` `?` `**`、最後の一致が勝つ)
- `--files-from <file|->`(NUL/改行区切り)
- `follow_symlinks`(既定 false、ループは警告してスキップ)
- `one_file_system`(Unix は st_dev、Windows はドライブプレフィックス)
- `modified_after/before`、`include_extensions` / `exclude_extensions`
- `skip_unreadable`
- originals フォルダ: キーパー優先+操作計画から常に除外
- これらを scan / exact / pdq / name / dirs / music の共通 walker に適用

### 非ゴール
- ACLや所有者に基づく権限フィルタ(rmlint の `--perms` 相当は、読み取り不可スキップに限定)
- `--match-links` 等のリンク同一視オプション(既存の hardlink 折りたたみ以上はやらない)
- GUI の本格的なフィルタ設定画面(設定全項目化は波4。ルート入力の `;` 区切りだけ波2で対応)
- xattr チェックサム、DB照合(波3)

### 反ゴール
- シンボリックリンク追従で走査ルートの外へ出ること(one-file-system とは別に、ループ検出とエラーは警告してスキップ)
- 既存 `Config` フィールドの削除、既存 CLI の意味変更(既定値は現行と同じ)
- `samples/` を使う新規テスト

## 3. 制約

- Rust edition 2024、追加依存なし(パターンは自前実装)
- `Config` は `#[serde(default)]`、既存フィールドは削除しない
- `src/lib.rs` の公開モジュールを保つ
- テストは ffmpeg 生成メディアのみを隔離フォルダに作り、そのフォルダだけを走査する
- 各タスクの終わりに `cargo test`(GUIを含むものは `--features gui`)が緑

## 4. アプローチ

| 論点 | 採用 | 不採用と理由 |
| --- | --- | --- |
| マルチルート | 結合+originals保護 | 完全分離(c)はルート間の重複が見えない |
| パターン | 自前の gitignore 風エンジン(`pattern.rs`) | 既存の `*` のみを拡張する案は `**`/否定/アンカーを表現できない。外部クレートは依存禁止 |
| リンク | `follow_symlinks: bool`+walkdir のループ検出 | リンク同一視までやるとデータモデルが膨らむ |
| 権限 | `skip_unreadable`(open を試す) | rmlint の uid/gid/perm マッチは対象が狭く、価値が低い |
| GUI | ルート入力の `;` 区切りのみ | フィルタUIは波4にまとめる |

walker の共通化: `scan.rs` の `walk_files` を `walk_roots` のラッパーにし、
`WalkOutcome { files: Vec<PathBuf>, skipped: Vec<(PathBuf, String)> }` を返す。
呼び出し側(exact/pdq/name/dirs/music)は `.files` を使い、skipped は CLI で警告表示する。

## 5. アーキテクチャ

### 5.1 パターンエンジン(`src/pattern.rs`)

```rust
pub struct PatternSet { rules: Vec<PatternRule> }
pub struct PatternRule { pub negated: bool, pub dir_only: bool, pub anchored: bool, pub parts: Vec<String> }
impl PatternSet {
    pub fn parse(lines: &[String]) -> Self;          // 空行と # コメントは無視
    pub fn is_excluded(&self, rel_path: &Path, is_dir: bool) -> bool; // 最後の一致が勝つ
}
```

- `rel_path` は走査ルートからの相対パス(常に `/` 区切りに正規化)。
- アンカー無しのルールは任意の祖先ディレクトリにも一致する(gitignore と同じ)。
- マッチはパス単位のセグメントマッチ。`**` は任意個のセグメント、`*`/`?` は1セグメント内。
- Windows では大文字小文字を無視する。
- 既存 `excluded_dirs: Vec<String>` は互換のため残し、各要素を「アンカー無し・dir_only」のルールとして
  同じエンジンに流す(`dir_matches_pattern` は互換ラッパーとして残す)。

### 5.2 walker(`src/scan.rs`)

```rust
pub struct WalkOutcome { pub files: Vec<PathBuf>, pub skipped: Vec<(PathBuf, String)> }
pub fn walk_roots(roots: &[PathBuf], config: &Config) -> WalkOutcome;
pub fn walk_files(root: &Path, config: &Config) -> Vec<PathBuf>; // 互換ラッパー
```

- 各ルートについて `WalkDir` を回す。ルートがファイルならその1本を返す。
- フィルタの適用順: ディレクトリ枝刈り(隠し・`.duplicates`・除外パターン・深さ・one-file-system)
  → ファイルのサイズ・拡張子・日付・読み取り可否。
- 隠しディレクトリの既定スキップは現行どおり(`include_hidden_dirs` で解除、`.duplicates` は常に除外)。
- `.duplicates` の除外は各ルート直下のもの(`root/.duplicates`)。
- `follow_symlinks` が true のとき `WalkDir::follow_links(true)`。ループ/権限エラーは `skipped` に積む。
- `one_file_system`: Unix はルートの `metadata.dev()` と比較、Windows は正規化したパスのドライブプレフィックス比較。

### 5.3 Config の追加フィールド

```rust
pub excluded_patterns: Vec<String>,          // gitignore 風ルール
pub follow_symlinks: bool,                   // false
pub one_file_system: bool,                   // false
pub modified_after_millis: Option<i64>,
pub modified_before_millis: Option<i64>,
pub include_extensions: Vec<String>,         // 空 = 全部
pub exclude_extensions: Vec<String>,
pub skip_unreadable: bool,                   // false
pub originals_folders: Vec<PathBuf>,         // 保護+キーパー優先
```

日付は CLI で `YYYY-MM-DD` を受け、UTC 0時の millis に変換する(`parse_date_millis`)。

### 5.4 originals の保護

- `selection::effective_keeper`: originals 配下のメンバーを最優先でキーパーにする
  (`keepers` 明示指定 > originals > 品質順 > 先頭)。
- `actions::plan` に `protected: &[PathBuf]` を追加し、originals 配下は決して計画しない
  (キーパーでなくても)。GUI/CLI は `config.originals_folders` を渡す。
- グループ化は originals 同士でも通常どおり報告する(保護は「消さない」意味で、「見つけない」ではない)。

### 5.5 stdin / CLI

- グローバル引数: `--exclude <pattern>`(繰り返し可)、`--follow-links`、`--one-file-system`、
  `--modified-after <YYYY-MM-DD>`、`--modified-before <YYYY-MM-DD>`、`--extensions <a,b>`、
  `--exclude-extensions <a,b>`、`--skip-unreadable`、`--files-from <path|->`、`--originals <folder>`(繰り返し可)。
- `--files-from` が指定されたら位置引数のルートは不要(両方あれば連結)。
- `find` は複数ルートを受け付ける: `videoduplicate find A B C`。
- 走査フィルタは全サブコマンドで同じ `Config` を使う。

### 5.6 GUI(最小)

- ルート入力欄は `;` 区切りの複数パスを受け付ける(`split_roots`)。`GuiSettings.root_input` はそのまま。
- originals は参照フォルダと同じチップ UI を流用(入力+追加+削除)。
- その他のフィルタ行は波4(設定全項目化)で追加する。

## 6. タスク分割(工数)

| # | タスク | 工数 |
| --- | --- | --- |
| 1 | `pattern.rs`(gitignore風エンジン)+ excluded_dirs の互換統合 | M |
| 2 | Config フィールド + `walk_roots`(マルチルート、日付/拡張子/読み取り可否、one-file-system、follow-links)+ 呼び出し側の共通化 | M |
| 3 | originals 保護(キーパー優先+plan の protected) | S |
| 4 | CLI フラグと `--files-from` / GUI の `;` 区切りルート+originals チップ | M |
| 5 | ドキュメント更新 | S |

並列バッチ:
- A: 1, 2(パターンと walker は同じ scan.rs/config.rs を触るので **直列**にする。1 → 2)
- B: 3(2 の後)
- C: 4(2, 3 の後)
- D: 5

## 7. 決定済みの設計判断(私のコール)

1. マルチルートは結合で、originals は「保護+キーパー優先」。分離比較はしない。
2. パターンは自前実装(依存を増やさない)。`excluded_dirs` は同じエンジンに統合する。
3. リンク追従は opt-in。ループと権限エラーは警告してスキップし、走査全体を失敗させない。
4. one-file-system の Windows 判定はドライブプレフィックス比較(ボリュームマウントの完全判定はしない)。
5. 権限フィルタは `skip_unreadable`(open を試す)のみ。
6. originals は「削除しない」であり「比較しない」ではない。
7. GUI はルートの `;` 区切りと originals チップのみ。他のフィルタ UI は波4。
8. 日付フィルタは UTC の `YYYY-MM-DD` 解釈。

## 8. 検証方法

- `pattern.rs`: アンカー、`**`、否定、dir_only、最後の一致、Windows 大文字小文字、既存 excluded_dirs 互換。
- walker: tempdir に生成コーパスを作り、複数ルート・サイズ・拡張子・日付(set_times で mtime 設定)・
  隠し・除外・深さ・one-file-system(同一ドライブは通る)・follow-links(リンク作成は権限が無ければスキップ)。
- originals: `plan` が originals を絶対に含まない、キーパーが originals 優先。
- CLI: 各フラグの解析と `--files-from -`(パイプ)。
- GUI: `split_roots` のユニットテスト。
- すべての統合テストは隔離フォルダのみ。

## 9. リスク

- パターンエンジンのセマンティクスが gitignore と微妙にずれる → 代表ケースをユニットテストで固定
- `follow_symlinks` で走査量が爆発する → ループ検出+警告、既定オフ
- originals 保護がグループ化と矛盾して「消せない重複」が残る → 保護は操作だけに効かせ、表示は通常どおり
- `walk_roots` への移行で既存呼び出しが壊れる → `walk_files` の互換ラッパーを残し、既存テストで担保
- Windows の one-file-system が不正確 → ドライブ単位で十分とし、ドキュメントに書く

## 10. ビルダーに残すこと

- パターン照合の正確な再帰アルゴリズムとセグメントの正規化
- `WalkOutcome.skipped` のメッセージ形式
- `--files-from` の NUL/改行の判定方法
- 日付文字列のパースとエラー表示
- originals チップ UI の詳細

## 11. ビルダーチェックへの回答

1. **マルチルートでの所有権**: 隔離などの操作は「そのファイルを含む最も近いルート」の `.duplicates` に対して行う。
   `actions::execute` は `roots: &[PathBuf]` を受け取り、含むルートが無いパスは失敗として記録する。
   レポート/セッションの `root` は先頭ルート(プライマリ)とし、`ReportData.roots: Vec<String>`
   (`#[serde(default)]`)に全ルートを残す。並列度は先頭ルートのデバイス種別で決める
   (ネットワークが混在する場合は保守的に 1)。
2. **適用範囲**: 共有 walker は全モードでマルチルート。CLI の位置引数は `find`/`scan` のみ複数可で、
   他コマンドは従来どおり1つ。`--files-from` は全コマンドで位置引数と連結されるため、
   実質すべてのモードがマルチルートになる。各モードの公開関数は単一ルートの互換ラッパーを残し、
   `*_roots` 版を追加する。
3. **originals 保護の範囲**: `plan` だけでは足りない。
   (i) キーパー選択で originals を最優先(複数あれば `originals_folders` の順→パス順で先頭)、
   (ii) `execute_hardlink` はどちらかが originals なら拒否(`force_hardlink` 時のみ可)、
   (iii) `movable_paths_for` にも originals ガードを足す(キーパーになっていれば実質外れるが二重に守る)。
4. **dirs の共有 walker**: `WalkOutcome` に `dirs: Vec<(PathBuf, usize)>`(パスと深さ)を追加し、
   `folder_digest` はそれを使う。ファイル親からの再構成はしない(空フォルダや全除外フォルダの
   結果が変わってしまう)。
5. **`--files-from` の意味**: 列挙パスは追加ルートとして扱う。ディレクトリは通常に展開され、
   **明示されたファイルはそのまま含める**(ユーザーが名指ししたため、拡張子/サイズ/日付フィルタは
   適用しない)。パターンのアンカーは各パスの親ディレクトリ基準。明示ファイルは
   `--exclude` に一致した場合だけ除外する。
6. **`skipped` の表出**: `scan` は `ScanOutcome.errors` に、`pdq` は `PdqOutcome.errors` に積む。
   `exact`/`name`/`dirs`/`music` は既存の戻り型を保つため黙ってスキップする(現行と同じ)。
   警告が出るのは CLI の `find`/`scan`/`pdq` で、ドキュメントに明記する。

