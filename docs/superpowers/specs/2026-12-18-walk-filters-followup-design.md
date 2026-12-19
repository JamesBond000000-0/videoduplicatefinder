# 走査フィルタ追補 設計

日付: 2026-12-18
状態: 実装済み(2026-12-18、タスク1〜3)
関連: `docs/superpowers/specs/2026-12-18-walk-filters-design.md`

## 1. 意図

走査フィルタ波で残った3点を埋める: リンク同一視オプション、ACL/所有者フィルタ、gitignore完全パリティ。

## 2. ゴール / 非ゴール

### ゴール
- `Config.include_symlinks: bool`(既定 false): ファイルへのシンボリックリンクをリンク先の内容として含める(壊れたリンクはスキップ)。既存の `follow_symlinks`(ディレクトリ追従)とは別
- `Config.isolate_roots: bool`(既定 false): グループ化を同一ルート内のペアに限定する(fclones `--isolate` 相当)
- `Config.skip_readonly: bool`(全OS)、`Config.allowed_uids: Vec<u32>` / `allowed_gids: Vec<u32>`(`cfg(unix)`、空=すべて)
- gitignore完全パリティ: 中間スラッシュを含むルールのルートアンカー、`\!`/`\#` などのエスケープ、Windows の `\` 正規化
- 新しい Config フィールドは設定UIに行を持つ(前波の「全項目到達可能」を維持)

### 非ゴール
- ハードリンク同一視の再実装(既存 `treat_hardlinks_as_one` が担当)
- ACL の完全な評価(Windows DACL 等)。mode/uid/gid と readonly に限定
- gitignore の全エッジケースの網羅(代表ケースをテストで固定)

### 反ゴール
- `isolate_roots` で操作対象の選び方を変えること(グループ化だけに効く)
- 権限フィルタを既定で有効にすること(既定はすべて無効)
- `samples/` を使う新規テスト

## 3. 制約

- 追加依存なし、`Config` は serde(default)、`src/lib.rs` の公開モジュールを保つ
- テストは ffmpeg 生成メディアのみを隔離フォルダに作り、そのフォルダだけを走査する
- 各タスクの終わりに `cargo test`(GUIは `--features gui`)が緑

## 4. アーキテクチャ

### 4.1 リンクオプション(`scan.rs`, `config.rs`)
- walker: `include_symlinks` のとき、`file_type().is_symlink()` でも `metadata()`(リンク先)がファイルなら含める。壊れていれば `skipped`。
- `isolate_roots`: `scan::path_root(path, roots) -> Option<usize>` を追加し、比較のペアフィルタで「同じルート番号」のペアだけ許可する(CLI/GUI が roots を渡す)。

### 4.2 権限フィルタ(`scan.rs`, `config.rs`)
- ファイル判定の最後に `skip_readonly`(metadata.permissions().readonly())。
- `#[cfg(unix)]`: `allowed_uids`/`allowed_gids` が空でなければ `MetadataExt::{uid,gid}` で判定。
- GUI 行: ブールと CSV 数値リスト。

### 4.3 gitignore パリティ(`pattern.rs`)
- `anchored = 先頭 '/' または(末尾 '/' を除いた)セグメント数 > 1`。
- エスケープ: 行頭 `\!`/`\#` はリテラル、`\<x>` はセグメント内で `<x>` に展開する。
- Windows では非エスケープの `\` を `/` に正規化する。

## 5. 検証

- `include_symlinks`: tempdir でリンク作成(権限が無ければスキップ)、リンク先と同じ内容のコピーが同一グループになる。
- `isolate_roots`: 2ルートに同一内容を置き、isolate 有効時はグループにならない/無効時はなる。
- 権限: readonly ファイルのスキップ(全OS)、`#[cfg(unix)]` の uid/gid。
- gitignore: `doc/frotz` のアンカー、`\!important`、`\#temp`、Windows 正規化。
- GUI: 追加ラベルが検索できる。
- 既存テストが全緑。
