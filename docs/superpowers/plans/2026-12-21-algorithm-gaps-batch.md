# アルゴリズム・比較ギャップ 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 「アルゴリズム・比較」カテゴリの残りのうち、実用価値とテスト可能性がある2件(ペア単位の分類指標、エントリ単位のペア制約)を実装する。

**Architecture:** 既存の共有コアに小さな純関数を足す。指標は `src/eval.rs` の既存メトリクス群の隣、制約は `src/scan.rs` の `pair_matches_constraints` と比較ループの隣。CLI は `src/main.rs` の既存オプションループに足し、GUI は同じ `Config` を共有する。

**Tech Stack:** Rust edition 2024, std のみ(追加依存なし)。

**Spec:** `docs/COMPETITIVE-ANALYSIS.md`(根拠), `docs/superpowers/specs/2026-12-20-file-ops-cli-design.md`(CLI の作法)

## Global Constraints

- 追加依存なし。`Config`/`GuiSettings` は `#[serde(default)]` を保ち、既存フィールドを削除しない。
- `src/lib.rs` の公開モジュールを保つ(追加のみ)。
- **テストに使う動画・画像は FFmpeg で生成した合成サンプルだけ**。隔離した一時フォルダに作り、そのフォルダだけを走査する。実在のメディアは `samples/` に隔離し、テストからは読まない。この計画のテストはテキストファイルとtempdirだけで足りる。
- 破壊的操作は dry-run 既定・サイズ+mtimeの再検証・グループごとに最低1本保護(この計画は破壊的操作を追加しない)。
- 既存の既定テキスト出力と既存 CLI 挙動を変えない(新しい制約は opt-in)。
- Windows のパス比較は大小文字を無視する。
- 各タスクの終わりに `cargo test` が緑の状態でコミットする。

## Review Focus

1. **指標の空入力** → 検出も真値も空のとき 0 を返し、NaN やゼロ除算にならない。
2. **ペアの数え方** → 3本のグループは3ペア。同じペアが複数グループから来ても二重に数えない。
3. **エントリ制約の欠損値** → 解像度や撮影日が不明なファイルは拒否せず、既知で不一致のときだけ拒否する。
4. **比較ループの網羅** → 通常比較・サンプル毎比較・`--against-db` の3箇所すべてで同じ制約が効き、PDQ は対象外と明記される。
5. **CLI の衝突** → 新しいフラグが `--same-name`/`--same-dirname` と衝突せず、既定では何も変えない。

---

## 対象ファイルと責務

| ファイル | この計画での責務 |
| --- | --- |
| `src/eval.rs` | `PairMetrics`, `pair_metrics`, `EvalScores` への追加 |
| `src/main.rs` | eval の出力行、`--require-same-dimensions` / `--same-capture-date` |
| `src/config.rs` | `pair_same_dimensions`, `pair_same_capture_date` |
| `src/scan.rs` | `entry_pair_matches` と3つの比較ループへの配線 |

Task 1 と Task 2 は独立。順序はどちらでもよいが、番号順に実行する。

---

### Task 1: ペア単位の分類指標

**Files:**
- Modify: `src/eval.rs`, `src/main.rs`
- Test: `src/eval.rs` の `mod tests`

**Interfaces:**
- Produces: `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct PairMetrics { pub true_positives: usize, pub false_positives: usize, pub false_negatives: usize }`
- Produces: `impl PairMetrics { pub fn precision(&self) -> f32; pub fn recall(&self) -> f32; pub fn f1(&self) -> f32 }`
- Produces: `pub fn pair_metrics(detected: &BTreeSet<BTreeSet<PathBuf>>, truth: &BTreeSet<BTreeSet<PathBuf>>) -> PairMetrics`
- Produces: `EvalScores` に `pub pairs: PairMetrics`
- Produces(CLI): eval の出力に `Precision: {:.3}` / `Recall: {:.3}` / `F1: {:.3}`

- [ ] **Step 1: 失敗するテストを書く**

```rust
#[test]
fn pair_metrics_counts_pairs_not_groups() {
    let group = |paths: &[&str]| -> BTreeSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    };
    let truth: BTreeSet<BTreeSet<PathBuf>> = [group(&["a", "b", "c"])].into();
    let detected = truth.clone();
    let same = pair_metrics(&detected, &truth);
    assert_eq!((same.true_positives, same.false_positives, same.false_negatives), (3, 0, 0));
    assert_eq!((same.precision(), same.recall(), same.f1()), (1.0, 1.0, 1.0));

    let partial: BTreeSet<BTreeSet<PathBuf>> = [group(&["a", "b"]), group(&["a", "x"])].into();
    let mixed = pair_metrics(&partial, &truth);
    // (a,b) matches; (a,x) is wrong; (a,c) and (b,c) were missed.
    assert_eq!((mixed.true_positives, mixed.false_positives, mixed.false_negatives), (1, 1, 2));
    assert!((mixed.precision() - 0.5).abs() < 1e-6);
    assert!((mixed.recall() - 1.0 / 3.0).abs() < 1e-6);
}

#[test]
fn pair_metrics_is_zero_without_pairs() {
    let empty: BTreeSet<BTreeSet<PathBuf>> = BTreeSet::new();
    let metrics = pair_metrics(&empty, &empty);
    assert_eq!((metrics.precision(), metrics.recall(), metrics.f1()), (0.0, 0.0, 0.0));
}
```

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib eval::tests::pair_metrics`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

`fn group_pairs(groups: &BTreeSet<BTreeSet<PathBuf>>) -> BTreeSet<(PathBuf, PathBuf)>` で各グループの全組み合わせを昇順ペアとして集める(集合なので重複しない)。`true_positives = detected ∩ truth`、`false_positives = detected - truth`、`false_negatives = truth - detected`。指標は分母0なら0.0。`evaluate` で `pairs: pair_metrics(...)` を埋め、`EvalScores` の構築箇所を更新する。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib eval::tests`
Expected: PASS

- [ ] **Step 5: CLI の eval 出力に3行足す**

`main.rs` の eval 表示に `Precision: {:.3}`、`Recall: {:.3}`、`F1: {:.3}` を `scores.pairs` から追加する。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/eval.rs src/main.rs
git commit -m "feat(eval): pair-level precision, recall and F1"
```

---

### Task 2: エントリ単位のペア制約(同一解像度・撮影日)

**Files:**
- Modify: `src/config.rs`, `src/scan.rs`, `src/main.rs`
- Test: `src/scan.rs` の `mod tests`

**Interfaces:**
- Produces: `Config::pair_same_dimensions: bool`, `Config::pair_same_capture_date: bool`(既定 `false`)
- Produces: `pub fn entry_pair_matches(a: &ScannedEntry, b: &ScannedEntry, config: &Config) -> bool`
- Produces(CLI): `--require-same-dimensions`, `--same-capture-date`

- [ ] **Step 1: 失敗するテストを書く**

既存の `ScannedEntry` テストヘルパを使い、`..base.clone()` で差分を作る:

```rust
#[test]
fn entry_pair_constraints_skip_known_mismatches_only() {
    let base = entry("a.mp4", 10.0, 0);
    let hd = ScannedEntry { width: Some(1920), height: Some(1080), ..base.clone() };
    let sd = ScannedEntry { width: Some(1280), height: Some(720), ..base.clone() };
    let unknown = ScannedEntry { width: None, height: None, ..base.clone() };
    let config = Config { pair_same_dimensions: true, ..Config::default() };
    assert!(entry_pair_matches(&hd, &hd, &config));
    assert!(!entry_pair_matches(&hd, &sd, &config));
    assert!(entry_pair_matches(&hd, &unknown, &config), "unknown dimensions impose no constraint");
    assert!(entry_pair_matches(&hd, &sd, &Config::default()), "off by default");

    let day = 86_400_000i64;
    let monday = ScannedEntry { captured_millis: Some(2 * day + 1000), ..base.clone() };
    let monday_later = ScannedEntry { captured_millis: Some(2 * day + 5000), ..base.clone() };
    let tuesday = ScannedEntry { captured_millis: Some(3 * day + 1000), ..base.clone() };
    let dated = Config { pair_same_capture_date: true, ..Config::default() };
    assert!(entry_pair_matches(&monday, &monday_later, &dated));
    assert!(!entry_pair_matches(&monday, &tuesday, &dated));
    assert!(entry_pair_matches(&monday, &unknown, &dated));
}
```

さらに、既存の `compare_pair_filter_can_exclude_pairs` と同じ形の比較レベルテストを1本足し、解像度の違う2エントリが `Config { pair_same_dimensions: true, .. }` でグループにならないことを確認する(配線の確認)。

- [ ] **Step 2: 失敗を確認**

Run: `cargo test --lib scan::tests::entry_pair_constraints`
Expected: FAIL(未定義)

- [ ] **Step 3: 実装する**

- 解像度: 両方に width と height があるときだけ `(width, height)` を比較し、不一致なら `false`。
- 撮影日: 両方に `captured_millis` があるときだけ `millis.div_euclid(86_400_000)` を比較し、不一致なら `false`。
- どちらも無効なら `true`。

`compare_entries_with` の2つのペア比較箇所と `against_db_groups_with_stats` のペア比較箇所で、`pair_allowed(...)` の直後に `entry_pair_matches(&a, &b, config)` を要求する。PDQ パイプライン(`PdqEntry` は解像度・撮影日を持たない)には適用しないことを関数の doc コメントに明記する。

- [ ] **Step 4: テストが通ることを確認**

Run: `cargo test --lib scan::tests`
Expected: PASS

- [ ] **Step 5: CLI フラグを足す**

引数ループに `"--require-same-dimensions" => config.pair_same_dimensions = true,` と `"--same-capture-date" => config.pair_same_capture_date = true,` を追加し、`usage()` に2行足す。

- [ ] **Step 6: コミット**

Run: `cargo test`
Expected: PASS

```bash
git add src/config.rs src/scan.rs src/main.rs
git commit -m "feat(compare): dimension and capture-date pair constraints"
```

---

## この計画でやらないこと(理由付き)

アルゴリズム・比較カテゴリの残りは、既に実装済みか、このツールでは利得が小さいため見送る:

- **GPU 実行プロバイダ(ONNX EP)** (imagededup): この環境に GPU が無く、ort の EP はプラットフォーム別パッケージを伴う。GPU ターゲットができたときに別計画で。
- **ハッシュアルゴリズムの選択** (rdfind/fclones/rmlint/czkawka): 相互運用の必要が無く、キャッシュの `content_hash` はアルゴリズム ID を持たないため切替には移行が必要。
- **段階ハッシュのサイズ設定・content hash 省略** (fclones): 現在の 4KiB→64KiB→全文の3段で足りる。省略は正しさを速度と引き換えにする。
- **漸進的ハッシュ・区間ハッシュ** (rmlint): 既存の段階ハッシュが同じ役割を果たす。区間指定は用途が無い。
- **画像ハッシュ64bit・リサイズフィルタ・MSE スコア** (czkawka/difPy/imagededup): ハッシュは既に u64、縮小は box average 固定、類似度は percent difference と SSIM で既に報告している。
- **ワード照合の詳細**(フィールド順・類似語・重み) (dupeGuru): 調整するためのラベル付きコーパスが無く、token-set 照合で足りる。
- **音楽タグの近似比較・指紋ゲート** (czkawka): 指紋はファイル単位で計算済みなので、ペアのゲートで節約できるのは安い窓照合だけ。
- **動画比較の詳細ノブ** (czkawka): 窓数=`thumbnail_count`、サンプル秒=`max_sampling_duration_seconds`、サブクリップ率=`partial_clip_min_ratio` として既にある。残るクロップ検出は任意サイズへの再サンプリングが必要で、黒/白ピクセル無視がレターボックスの大半を既にカバーする。
- **PDQ の鏡像比較** (VDF): まれなケースで、位置ごとに8ハッシュを保存する必要がある。
