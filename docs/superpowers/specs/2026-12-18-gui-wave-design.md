# GUI拡張(進捗/キャンセル・設定全項目・品質順) 設計

日付: 2026-12-18
状態: 実装済み(2026-12-18、タスク1〜5)
関連: `docs/superpowers/specs/2026-12-18-data-model-design.md`, `docs/IMPLEMENTATION-LIST.md`

## 1. 意図

既存GUIの3つの穴を埋める: 長いスキャン中の進捗とキャンセル、Config 全項目の設定UI化、
品質基準の並べ替え/有効化エディタ。設定全項目は (a) 手書き行のセクション拡張で行う
(検索可能・型ごとのウィジェット・JSON手編集を残さないため。(b) の中途半端さと
(c) の型安全性の欠如を避ける)。

## 2. ゴール / 非ゴール / 反ゴール

### ゴール
- スキャン進捗(処理済み/総数、ステージ名、プログレスバー)とキャンセルボタン
- キャンセルは「実行中のファイルを最後まで処理してから停止し、結果は破棄」(ffmpeg 子プロセスを
  途中で殺す仕組みが無いため)。停止後は以前の結果を保つ
- Config の全フィールドを設定ウィンドウから編集できる(検索可能)
- 品質基準の並べ替え(上/下)と有効/無効化、BESTバッジと推奨キーパーへの即時反映
- 入力テキストは有効な値だけを Config に反映し、無効な値は赤字で表示して保持しない

### 非ゴール
- スキャンの一時停止/再開(キャンセルのみ)
- 設定のプリセット/プロファイル管理の拡張
- Web UI、多言語化、選択式ビルダー、HTMLエクスポート

### 反ゴール
- 進捗コールバックをライブラリの必須引数にしない(既存 `scan` のシグネチャを保つ)
- キャンセルで完了済みの結果を壊すこと(破棄して以前の表示を維持)
- 無効な入力で Config を壊すこと
- `samples/` を使う新規テスト

## 3. 制約

- Rust edition 2024、eframe/egui 0.38、追加依存なし
- `Config`/`GuiSettings` は serde(default) を保つ
- `src/lib.rs` の公開モジュールを保つ
- テストは ffmpeg 生成メディアのみを隔離フォルダに作り、そのフォルダだけを走査する
- 各タスクの終わりに `cargo test`(GUIは `--features gui`)が緑

## 4. アプローチ

| 論点 | 採用 | 不採用と理由 |
| --- | --- | --- |
| 設定UI | 既存 `SECTIONS` 方式を5セクションに拡張 | JSONエディタは検索性と型安全性を失う。よく使う項目だけのUIは不満を半分しか解消しない |
| 進捗通知 | `scan_with_control(root, config, cache, source, control)` を追加し、既存 `scan` は制御なしで委譲 | `scan` のシグネチャ変更は全呼び出しを壊す |
| 進捗の粒度 | ファイル完了ごと(並列ワーカーが原子的カウンタを進め、メインスレッドが mpsc で GUI に送る) | フレーム単位は通知過多 |
| キャンセル | `Arc<AtomicBool>` をワーカーが各ファイル開始前に確認 | 実行中の ffmpeg を殺すには子プロセスハンドルが要り、既存の FrameSource 抽象に無い |
| テキスト入力の下書き | `GuiSettings.settings_drafts`(serde default)に保存し、パース成功時だけ Config へ反映 | egui の一時メモリは再起動で消え、テストしづらい |
| 品質順 | `settings.quality_order`/`quality_disabled` を直接編集し `keeper_memo.invalidate()` | 別の保存場所を作ると二重管理 |

## 5. アーキテクチャ

### 5.1 進捗とキャンセル

- `scan.rs`:
  ```rust
  pub struct ScanControl<'a> {
      pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
      pub on_progress: Option<&'a (dyn Fn(ScanProgress) + Sync)>,
  }
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub struct ScanProgress { pub done: usize, pub total: usize, pub stage: ScanStage }
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum ScanStage { Probing, Sampling, Hashing }
  pub fn scan_with_control(root: &Path, config: &Config, cache: &mut Cache,
      source: &dyn FrameSource, control: &ScanControl<'_>) -> anyhow::Result<ScanOutcome>;
  pub fn scan(...) -> anyhow::Result<ScanOutcome>; // ScanControl::default() で委譲
  pub fn cancelled(control: &ScanControl<'_>) -> bool;
  ```
- ワーカーは各パスの処理前に `cancelled` を確認し、キャンセル時は取得済みの仕事だけ完了させる。
  完了ごとに `done` を進め、`on_progress` を呼ぶ(1ファイル1回)。
- `ScanOutcome` に `pub cancelled: bool` を追加(`Default` で false)。
- GUI(`app.rs`):
  ```rust
  enum ScanMessage { Progress { done: usize, total: usize, stage: &'static str }, Finished(Result<ScanPayload, String>) }
  ```
  `scan_rx: Option<Receiver<ScanMessage>>` に変更。GUIは `ProgressBar` と「Cancel」ボタンをツールバーに表示し、
  キャンセルは `Arc<AtomicBool>` を立てる。`Finished(Ok(outcome))` で `outcome.cancelled` なら
  「Scan cancelled」と表示し、以前のエントリ/グループを保つ。
- ステージ名は `scan` 内の処理段階(AI埋め込み、PDQ、部分一致は別パスなので GUI 側で「AI」「PDQ」「Partial」を付ける)。

### 5.2 設定全項目

- `settings_ui.rs` の `SECTIONS` を次の5セクションに拡張する(すべて検索対象):
  - **Comparison**: Visual fingerprint, Comparison side, Hash side, Tolerance preset, Similarity percent,
    pHash quorum, Duration tolerance %, Min/Max duration difference, Ignore black/white pixels,
    Max sampling duration, Rotated compare, Mirror compare, SSIM confirmation + threshold,
    AI similarity + threshold, AI partial hit %, Partial clip min ratio/similarity/visual threshold
  - **Filters**: Minimum/Maximum file size, Include/Exclude extensions, Modified after/before,
    Excluded folders (existing), Excluded patterns, Maximum depth, Include hidden folders,
    Follow symlinks, One file system, Skip unreadable
  - **Scan**: Thumbnails per video, Scan threads, Treat hardlinks as one, Check broken media,
    Exact all files, Verify..., Music tag/content thresholds, Name similarity threshold + size tolerance
  - **Folders**: Folder states editor(path + state ComboBox のリスト、追加/削除)
  - **Advanced**: AI model spec(input/output name, input size, mean, std), Force hardlink,
    Reference folders は既存のチップUIのまま
- 行の実装パターンは既存 `RowFn` を踏襲する。数値は `DragValue`/`Slider`、enum は `ComboBox`、
  真偽は `checkbox`、文字列リストは既存 `string_list`、日付と mean/std は下書き文字列 + パース。
- `settings.rs`:
  ```rust
  #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
  #[serde(default)]
  pub struct SettingsDrafts {
      pub modified_after: String,
      pub modified_before: String,
      pub ai_mean: String,
      pub ai_std: String,
      pub folder_state_path: String,
  }
  // GuiSettings に pub drafts: SettingsDrafts
  ```
- パース補助(テスト対象、`settings.rs`):
  - `pub fn parse_csv_list(text: &str) -> Vec<String>`(カンマ/空白区切り、空要素除去)
  - `pub fn parse_triplet(text: &str) -> Option<[f32; 3]>`
  - 日付は既存 `config::parse_date_millis`
- 反映規則: パースが `Ok` のときだけ Config を書き換え、`Err` は下書きを保持して行の下に赤字で理由を出す。

### 5.3 品質順エディタ

- 設定「Quality」セクション: `quality_order` の各行に Up / Down / 有効チェックボックス。
- 変更は `settings.quality_order` / `quality_disabled` を直接更新し、`keeper_memo.invalidate()`。
- 無効化した基準は比較から外れ、BESTバッジと推奨キーパーが次のフレームで変わる。

### 5.4 タスク分割(工数)

| # | タスク | 工数 |
| --- | --- | --- |
| 1 | `ScanControl`/`ScanProgress`/キャンセル(scan.rs、既存 `scan` は互換) | M |
| 2 | GUI の進捗バー/キャンセル(ScanMessage、app.rs) | M |
| 3 | 設定サーフェス1: 下書き/パース補助 + Comparison/Scan セクション(settings.rs, settings_ui.rs) | M |
| 4 | 設定サーフェス2: Filters/Folders/Advanced セクション + folder states エディタ(settings.rs, settings_ui.rs) | M |
| 5 | 品質順エディタ(settings_ui.rs) | S |
| 6 | ドキュメント | S |

並列バッチ:
- A: 1, 5(scan.rs と settings_ui.rs で重複なし)
- B: 2, 3(app.rs と settings.rs+settings_ui.rs で重複なし)
- C: 4(3 の後、settings.rs/settings_ui.rs を共有)
- D: 6

## 6. 決定済みの設計判断(私のコール)

1. キャンセルは「実行中のファイルを完了してから停止、結果破棄」。即時中断はしない。
2. 進捗はファイル完了単位。ステージ名はスキャン段階と後続パス(AI/PDQ/Partial)を GUI 側で合成。
3. 設定は既存 `SECTIONS` 方式で全 Config フィールドを露出する。
4. テキスト入力の下書きは `GuiSettings.settings_drafts` に保存し、パース成功時のみ反映。
5. 品質順は既存の設定フィールドを直接編集し、メモを無効化する。
6. 既存 `scan` のシグネチャは変えず `scan_with_control` を追加する。

## 7. 検証方法

- 進捗: フェイクソースで `on_progress` がファイル数ぶん呼ばれ、done が単調増加し total が一致する。
- キャンセル: 途中でフラグを立てると `ScanOutcome.cancelled` が true で、全ファイルを処理しない(処理済みは保持)。
- パース補助: `parse_csv_list`/`parse_triplet` の正常・異常。
- 品質順: up/down の入れ替え、無効化で `rank` が変わる。
- 設定行: 新しい各ラベルが検索でヒットする。
- 既存テストが全緑(既定挙動は不変)。

## 8. リスク

- 進捗コールバックのスレッド間呼び出し → `Sync` を要求し、GUI は mpsc 送信のみ
- キャンセル後に中間キャッシュが残る → 次回スキャンが再利用するだけで害はない
- 設定行の増大でウィンドウが巨大化 → スクロール + 検索(既存)
- 下書きのシリアライズで設定ファイルが肥大 → 小さな文字列のみ
- 無効値の反映漏れ → パース成功時のみ書き換える規則をテストで固定

## 9. ビルダーに残すこと

- `ScanMessage` の正確なチャネル構成とポーリング
- 各設定行のウィジェットとラベル一覧の完全な表
- folder states エディタの行UI
- 品質順の上下ボタンの境界処理(先頭/末尾)

## 10. ビルダーチェックへの回答

1. **進捗/キャンセルの到達範囲**: キャンセルトークンはサンプリングパス(ファイル単位)と PDQ パス
   (ファイル単位)に渡す。AI埋め込み・比較・部分一致はフェーズ境界でトークンを確認し、
   立っていればそのフェーズを開始しない(結果は破棄)。進捗はサンプリングと PDQ がファイル単位、
   AI/部分一致はステージラベルのみ。`ScanStage { Sampling, Pdq, Ai, Partial, Comparing }` は
   **パス全体のラベル**で、各パスを駆動する側が設定する(1ファイルの内部段階ではない)。
2. **「全項目」の範囲**: GUI のどこかから到達できること全フィールドを意味する。
   `originals_folders` と `reference_folders` は既存のツールバーチップが担当し、設定内には
   ポインタ行を置く。それ以外(`include_images`, `enable_partial_clip_detection`,
   `partial_clip_require_visual_match`, `music_compare_content`, `music_duration_tolerance_percent`,
   `enable_ai_partial_detection`, legacy の `use_phashing`/`combine_grayscale_and_phash`)は設定行を持つ。
   legacy 2つは「Profile が設定する」注記付き。
3. **下書きのライフサイクル**: 下書きは `Option<String>` で保持する。`None` は「未編集 = Config の値を表示」、
   `Some("")` は「クリア」、`Some(text)` はユーザー入力。パース成功で Config に反映し、下書きを `None` に戻す。
   不正な `Some(text)` は赤字表示で Config を変えない。triplet(mean/std)は空で既定値に戻す。
4. **ScanStage の意味**: 上記1のとおりパス全体のラベル。`scan_with_control` は `Sampling` を報告し、
   GUI は PDQ/AI/Partial/Comparing を各フェーズの開始時にセットする。
5. **設定行の再スキャン/ロック**: 変更は常に保存する。グループ結果に影響する行は「変更されたフレームで、
   ポインタが押されていないときに1回だけ再スキャン」する(スライダー連打で連続スキャンしない)。
   スキャン中は指紋行と同じく操作不可にする。
6. **AI行のフィーチャゲート**: 既存の AI similarity 行と同じく `#[cfg(feature = "onnx")]`。
   非 onnx ビルドでは表示しない(効かないコントロールを出さない)。
7. **`parse_csv_list` の利用者**: 拡張子の include/exclude 行は CSV テキスト欄として実装し、
   `parse_csv_list` を使う(文字列リストの `string_list` はパス系のリストに残す)。

