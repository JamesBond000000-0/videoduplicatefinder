# データモデル拡張 設計

日付: 2026-12-18
状態: 実装済み(2026-12-18、タスク1〜5)
関連: `docs/superpowers/specs/2026-12-18-walk-filters-design.md`, `docs/IMPLEMENTATION-LIST.md`

## 1. 意図

キャッシュをパスだけでなくファイル同一性で引き、消えたファイルは tombstone として残し、
DB全体照合(新規のみ比較)・DBの簡易ビューア・ignoreリスト管理・フォルダ状態の継承・
xattr チェックサムを追加する。ユーザー決定: DB照合は **(a) 新規のみ比較**、
tombstone は「照合対象から外すが行は残す」。

## 2. ゴール / 非ゴール / 反ゴール

### ゴール
- `files.identity`(dev+ino / volume+file index)によるキャッシュ再利用(rename/move で再有効化)
- `files.missing` フラグ(tombstone): 照合から除外し、`cache prune` は従来どおり削除
- `--against-db`: フォルダをスキャンし、DB内の(フォルダ外を含む)既存エントリと比較して
  「今回のフォルダに関係するグループ」だけを表示
- DBビューア(CLI): `cache list [--json]` / `cache search <substring>`
- ignoreリスト管理(CLI): `cache ignored list` / `cache ignored clear`
- フォルダ状態の継承: Reference / Excluded / Normal をディレクトリ単位で設定し、子は親を継承する
- xattr チェックサム: Unix のみ。値は `size:mtime:hash` で、読めたらハッシュ計算を省略する

### 非ゴール
- GUI の DBビューアや ignore リスト管理(CLI のみ)
- 双方向マージや DB を仮想ルートにする照合(b/c は不採用)
- Windows の xattr 代替(NTFS ADS など。説明を表示するだけ)
- フォルダ状態の継承を GUI で編集する(波4の設定UIで扱う)

### 反ゴール
- tombstone を自動で「消えた」と確定すること(ネットワークドライブの一時切断で誤爆するため、
  明示コマンドのみ)
- `--against-db` で DB の行を書き換えたり削除したりすること(読み取り専用)
- 既存の `cache prune` の意味を変えること
- `samples/` を使う新規テスト

## 3. 制約

- Rust edition 2024、追加依存なし(`same-file` は既に直接依存)
- `Config` は `#[serde(default)]`、既存フィールドは削除しない
- `src/lib.rs` の公開モジュールを保つ
- テストは ffmpeg 生成メディアのみを隔離フォルダに作り、そのフォルダだけを走査する
- xattr の FFI 部分は `#[cfg(unix)]`。値のエンコード/デコードは全OSでテストする
- 各タスクの終わりに `cargo test`(GUIを含むものは `--features gui`)が緑

## 4. アプローチ

| 論点 | 採用 | 不採用と理由 |
| --- | --- | --- |
| identity の保存 | `files.identity TEXT` 列 + インデックス | 別テーブルは join が増え、行の寿命管理も増える |
| tombstone | `files.missing INTEGER DEFAULT 0` | 行を消す方式は「以前見た」の履歴を失う |
| DB照合 | 新規エントリ × DBエントリのペアだけ許可してからグループ化 | 双方向マージは DB 全体の再グループ化で重い |
| フォルダ状態 | `folder_states: Vec<(PathBuf, FolderState)>`(最長一致が勝つ) | 既存の `reference_folders` だけでは Excluded を表せない |
| xattr | `cfg(unix)` の最小 FFI(getxattr/setxattr)+ 値の純粋なエンコード | 依存追加なしで実現。Windows は非対応と明示 |

## 5. アーキテクチャ

### 5.1 ファイル同一性とキャッシュ

- `cache.rs`:
  - `files` に `identity TEXT` 列を `has_column` マイグレーションで追加し、`CREATE INDEX IF NOT EXISTS files_by_identity ON files(identity)`。
  - `CachedFile.identity: Option<String>`。
  - `pub fn get_file_by_identity(&self, identity: &str) -> rusqlite::Result<Option<CachedFile>>`
  - `pub fn set_identity(&self, path: &str, identity: &str) -> rusqlite::Result<()>`
- `scan.rs`:
  - `pub fn file_identity(path: &Path) -> Option<String>`(same-file の Handle を `format!("{:?}")` ではなく
    OS ごとの数値から `"{dev}:{ino}"` / `"{volume}:{index}"` にする。`#[cfg]` で実装)
  - `scan_one` のルックアップ順: identity で検索 → 見つかればパスを relink(rename 再利用)→
    無ければ従来の path → content hash relink。
  - `prune_missing` とは別に `mark_missing(&self) -> rusqlite::Result<usize>`(存在しないパスを missing=1 に)。

### 5.2 tombstone と DBビューア(CLI)

- `cache.rs`: `pub fn mark_missing(&self) -> rusqlite::Result<usize>`、`pub fn list_files(&self, limit: Option<usize>) -> rusqlite::Result<Vec<CachedFile>>`、
  `pub fn search_files(&self, needle: &str) -> rusqlite::Result<Vec<CachedFile>>`、
  `pub fn clear_missing(&self) -> rusqlite::Result<usize>`。
- `main.rs` の `cache` サブコマンドに `tombstone`, `list [--json]`, `search <text>`, `ignored list`, `ignored clear` を追加。
- `cache prune` は missing 行も含めて従来どおり削除する。

### 5.3 DB全体照合(`--against-db`)

- `scan.rs`:
  - `pub fn entries_from_cache(cache: &Cache) -> rusqlite::Result<Vec<ScannedEntry>>`(missing=0 の行から、
    サンプルとメディア属性を復元する)
- `find` の流れ:
  1. 通常どおりフォルダをスキャン(新しいエントリ集合を得る)。
  2. `--against-db` のとき `entries_from_cache` を追加し、`compare_entries_with` に
     「少なくとも片方が新規」のペアフィルタを渡してグループ化。
  3. 新規パスを1つ以上含むグループだけを表示し、DB側のパスには `[db]` を付ける。
- 既存の ignore/参照フォルダフィルタと併用する。
- DBは読み取り専用(このモードで書き込みをしない)。キャッシュの読み込みは `Cache::open` のまま。

### 5.4 フォルダ状態の継承

- `config.rs`:
  ```rust
  pub enum FolderState { Normal, Reference, Excluded }
  pub folder_states: Vec<(PathBuf, FolderState)>,
  ```
  `Job` の意味:
  - `Reference`: 既存 `reference_folders` と同義(両方とも Reference なら比較しない)
  - `Excluded`: 走査時に枝刈りする(パターン除外と同じ)
  - `Normal`: 明示的に継承を打ち消す
- `selection.rs`: `pub fn folder_state_of(path: &Path, states: &[(PathBuf, FolderState)]) -> FolderState`
  (最長一致。無ければ Normal)。
- `reference_folders` は互換のため残し、読み込み時に `Reference` 状態へ合成する。
- `walk_roots`: `Excluded` のディレクトリを枝刈りする。
- `pair_allowed_by_reference` は `folder_state_of` を使うように拡張する(両方 Reference のときのみ false)。

### 5.5 xattr チェックサム(Unix)

- `cache.rs` または新 `xattr.rs`:
  - `pub fn encode_checksum(size: u64, mtime: i64, hash: &str) -> Vec<u8>` / `decode_checksum`
  - `#[cfg(unix)] pub fn read_checksum(path: &Path) -> Option<(u64, i64, String)>` / `write_checksum`
    (`extern "C" { fn getxattr(...); fn setxattr(...); }` を最小宣言。失敗は None)
- `scan_one`: ハッシュを計算した後に `write_checksum`。キャッシュ判定の前に `read_checksum` が
  size/mtime と一致すればそのハッシュを信頼する(blake3 の再計算を省略)。
- Windows では `read_checksum` は常に None(挙動は現行と同じ)。

### 5.6 タスク分割(工数)

| # | タスク | 工数 |
| --- | --- | --- |
| 1 | identity 列 + lookup/relink + `file_identity` | M |
| 2 | tombstone + DBビューア + ignore CLI | M |
| 3 | `entries_from_cache` + `--against-db` 照合 | M |
| 4 | フォルダ状態の継承 | M |
| 5 | xattr チェックサム(unix) | M |
| 6 | ドキュメント | S |

バッチ(直列 1→2→3→4→5→6。cache.rs / scan.rs / main.rs を共有するため並列化しない)。

## 6. 決定済みの設計判断(私のコール)

1. DB照合は(a) 新規のみ比較で、DBは読み取り専用。
2. tombstone は明示コマンドのみ。照合は missing=0 だけを見る。
3. identity は `files` の列 + インデックスで、パスより優先して検索する。
4. フォルダ状態は最長一致の単一リストで、`reference_folders` は Reference に合成する。
5. xattr は Unix のみ。Windows は非対応と表示し、テストはエンコード/デコードを全OSで行う。
6. DBビューアと ignore 管理は CLI のみ(`cache` サブコマンド)。
7. `cache prune` の意味は変えない。

## 7. 検証方法

- identity: 同一ファイルのリネーム後にキャッシュが再利用される(scan のテスト、tempdir)。
- tombstone: mark_missing が消えたパスだけを立て、`cache list` が missing を表示し、`--against-db` が除外する。
- DB照合: 生成コーパスを隔離フォルダAでスキャンして DB に残し、同じ内容をフォルダBにコピーして
  `--against-db` で B のファイルが A のパスとグループになる(実メディアは tempdir のみ)。
- フォルダ状態: 最長一致、Excluded の枝刈り、Reference のペア除外、Normal の打ち消し。
- xattr: エンコード/デコードの往復(全OS)、不正値は None。
- 既存テストが全緑。

## 8. リスク

- identity の取得失敗(ネットワーク共有) → None として従来のパス検索にフォールバック
- `--against-db` でメモリが増える(DB全エントリ) → 上限件数を設け、超えたら警告
- tombstone の誤爆 → 明示コマンドのみ
- xattr の FFI が未テスト(この環境は Windows) → 最小限の unsafe にし、値の論理は全OSでテストする
- フォルダ状態と既存 reference_folders の二重管理 → 読み込み時に合成し、テストで固定

## 9. ビルダーに残すこと

- identity 文字列の OS ごとの正確な作り方(volume serial / file index の取得)
- xattr の extern 宣言とエラーハンドリング
- `--against-db` の表示形式(`[db]` バッジ、グループの並び)
- `cache list/search` の列と JSON 形式
- フォルダ状態の Config シリアライズ形式(タプルの Vec かマップか)

## 10. ビルダーチェックへの回答

1. **`--against-db` の非重複と読み取り専用**: DB側エントリは**スキャン完了後に**取得し、
   「スキャン対象ルート配下のパス」または「スキャン済みエントリと同一 identity」の行を除外する。
   同一ファイルが new と db の両方に現れて自分自身とグループ化されることはない。
   「読み取り専用」は照合ステップの意味で、スキャン自身の upsert/relink は通常のスキャン動作として許す
   (`Cache::open` のマイグレーションも同様)。
2. **identity relink**: パス検索を先に行い、パスが未知のときだけ identity を使う。
   relink は「identity 一致行のパスが存在しない」ときだけ行う。同一 identity の行が複数ある場合は
   パスが存在する行を優先し、無ければパス順で先頭。identity は upsert のたびに(既存行にも)
   書き込む。並列ワーカー間の relink 競合は UNIQUE 制約エラーを無視して勝者に任せる。
3. **tombstone のライフサイクル**: `mark_missing` は `metadata` が **NotFound のときだけ** missing=1 にし、
   到達可能なパスは 0 に戻す。権限/ネットワークエラーは変更せず件数だけ報告する(誤爆防止)。
   `upsert_file` はそのパスを 0 に戻す(スキャンできた=存在する)。`CachedFile.missing: bool` を公開し
   `cache list` に表示する。解除は `cache tombstone --clear`。
4. **フォルダ状態と `reference_folders`**: `reference_folders` を実行時の権威のまま残し、
   `folder_state_of` は**問い合わせ時に** `reference_folders` を Reference として合成する(読み込み時ではない)。
   GUI のチップで追加した参照フォルダは即座に効く。操作保護(`without_reference_actions`)も
   `folder_state_of == Reference` を使う。`folder_states` の編集はこの波では設定 JSON 手編集のみ
   (GUI は波4、CLI は追加しない)。`Excluded` は既存の除外パターンと重なるが、継承を表現できる点が違う。
5. **CLI `find` のペアフィルタ**: ignore ペアと Reference フィルタを **`find` の全実行**に配線する
   (`--against-db` だけではない)。Reference 判定は `folder_state_of` を使う。これで通常 `find` と
   `--against-db` の結果が一致する。
6. **DB側エントリに掛けるフィルタ**: 走査フィルタ(サイズ/日付/拡張子/除外/one-file-system)は
   **スキャンしたフォルダにのみ**適用する(DB行は以前の設定でスキャンされたもの)。ただし
   `sample_one` と同じ指紋互換性(`is_compatible` + 期待サンプル位置)を満たさない行は除外し、
   除外件数を警告として表示する。kind(video/image)の不一致は既存の比較側で自然に落ちる。

