# 実装リスト(統合バックログ)

出典: `docs/COMPETITIVE-ANALYSIS.md`, `docs/PAPER-FEASIBILITY.md`, UI横断レビュー, 設定駆動アーキテクチャ方針。

優先度: **P0** = 次にやる / **P1** = その後 / **P2** = プロトタイプ。工数: **S** < 1日, **M** = 1〜3日, **L** > 1週間。

原則: 既存の強み(VDFパリティ、scan/compare分離、SQLiteキャッシュ、デイジーチェーン分割、安全な隔離、CLI/GUI共有コア、samplesのみの実動画テスト)は維持する。

---

## M1: 安全と設定の土台(P0)

| # | 項目 | 領域 | 出典 | 工数 |
| --- | --- | --- | --- | --- |
| M1-1 | 移動/削除直前のTOCTTOU再検証(mtime+size+inode) | 安全 | jdupes, fdupes, rmlint | S |
| M1-2 | グループごとの**キーパー保護**(最低1本は残す) | 安全/UI | dupeGuru, VDF | S |
| M1-3 | 移動の**確認ダイアログ+Undo+監査ログ** | 安全/UI | viddupe, rmlint, UIレビューF1 | M |
| M1-4 | エラーメッセージに**復帰方法**を含める | UI | UIレビューF2 | S |
| M1-5 | **dry-run操作計画**の出力(実行前に一覧) | 安全 | rmlint, rdfind, fclones | S |
| M1-6 | **Configの永続化**(TOML)+ GUI設定パネル | 設定 | VDF, UIレビューギャップ | M |
| M1-7 | **キャッシュキーに指紋アルゴリズム+バージョン+設定**を反映 | データ | 自分たちの設計 | S |
| M1-8 | **JSON/CSVエクスポート** | 機能 | jdupes, fclones, VDF | S |
| M1-9 | ハードリンク/dev-inode認識、**二重走査ガード** | 安全 | jdupes, fclones | S |

## M2: アルゴリズム強化

| # | 項目 | 領域 | 出典 | 工数 | 優先 |
| --- | --- | --- | --- | --- | --- |
| M2-1 | **PDQ 256bit** + 品質メトリクス + ゴールデンベクター検証 | 指紋 | PDQ/TMK | S | P0 |
| M2-2 | **BK-tree/VP-tree** でpHash近傍検索(全ペア比較の脱却) | 比較 | czkawka | S–M | P0 |
| M2-3 | **先頭+末尾プリハッシュ** → 全文ハッシュ | 走査 | fclones, czkawka, rdfind, fdupes | S | P0 |
| M2-4 | **デバイス種別に応じた並列度**(HDDはシーケンシャル) | 性能 | fclones, rmlint | S | P0 |
| M2-5 | **対角バンドDP**で部分一致の区間を特定 | 部分一致 | Fast PVCD | S | P0 |
| M2-6 | **Chamfer類似度**集約(挿入・順序替え・クロップに頑健) | 比較 | ViSiL | S | P1 |
| M2-7 | **SSIM二次確認**(既存グレーフレームを再利用) | 比較 | vidupe | S | P1 |
| M2-8 | **確信度フュージョン** + 検出根拠の表示 | 比較/UI | viddupe | M | P1 |
| M2-9 | **KNNグローバル特徴DB**(top-K動画スコアリング) | 比較 | Fast PVCD | M | P1 |
| M2-10 | キャッシュを**inode+チャンク+mtime**でキー化 + 保守コマンド(prune/clear/vacuum) | データ | fclones, fdupes | M | P1 |
| M2-11 | **漸進的ハッシュ**(読む量を段階的に×8) | 走査 | rmlint | M | P1 |
| M2-12 | **回転不変比較**(0/90/180/270) | 指紋 | czkawka, difPy | S | P1 |
| M2-13 | **増分スキャン**(スタンプファイル) | 走査 | rmlint | S | P1 |

## M3: UX・レビューワークフロー

| # | 項目 | 領域 | 出典 | 工数 | 優先 |
| --- | --- | --- | --- | --- | --- |
| M3-1 | **比較ビューア**(サムネイル並列/差分/詳細メタデータ) | UI | VDF, dupeGuru, imagededup | M | P1 |
| M3-2 | **自動選択ポリシー+Undo** | UI | VDF | M | P1 |
| M3-3 | **ペア無視リスト/グループブラックリスト**の永続化 | UI | dupeGuru, VDF | S | P1 |
| M3-4 | **品質スコア+推奨キープ+自動キープ**(best/oldest/newest) | UI | viddupe, difPy | M | P1 |
| M3-5 | **スキャンプロファイル**(意図で命名)+設定検索 | UI | VDF | S | P1 |
| M3-6 | パス表示の**省略+ツールチップ**、グループ見出しの**階層化** | UI | UIレビューF3/F4 | S | P1 |
| M3-7 | ステータス更新の**読み上げ対応** | UI | UIレビューF5 | S | P1 |
| M3-8 | **ウィンドウ最小サイズ**と狭幅時の折り返し | UI | UIレビューF6 | S | P1 |
| M3-9 | **単複対応ヘルパー**("(s)"の廃止) | UI | UIレビューF7 | S | P1 |
| M3-10 | グループ内の**共有フォルダ表示を一本化** | UI | UIレビューF8 | S | P2 |
| M3-11 | 無効ボタンの**理由表示** | UI | UIレビューF9 | S | P2 |
| M3-12 | **空状態の改善**(次の一歩を示す) | UI | UIレビューF10 | S | P2 |
| M3-13 | **用語統一**(quarantine vs .duplicates) | UI | UIレビューF11 | S | P2 |
| M3-14 | **ドライブ別進捗+一時停止/再開+段階名** | UI | VDF, czkawka | M | P1 |
| M3-15 | **セッション保存/復元**、最近の結果 | UI | dupeGuru, VDF | M | P2 |
| M3-16 | **参照フォルダモード**(マスターを保護) | 機能 | czkawka, dupeGuru | S | P1 |
| M3-17 | **レプリケーション数クエリ**(unique / keep N) | 機能 | fclones | S | P2 |
| M3-18 | 削除オプション(ゴミ箱/完全削除/**ハードリンク置換**) | 安全 | dupeGuru, czkawka, rmlint | M | P1 |

## M4: プロトタイプ(P2)

| # | 項目 | 出典 | 工数 |
| --- | --- | --- | --- |
| M4-1 | SSCD ONNXエクスポート + DINOv2との精度/速度比較 | SSCD | M |
| M4-2 | DINOv2パッチトークンでの領域マッチ(TD·CS) | ViSiL | M |
| M4-3 | PDQの回転・鏡像バリアント | PDQ | S |
| M4-4 | extfilter(サイズ/日付/拡張子/パス) | jdupes | S |
| M4-5 | 段階ごとのマッチ診断(どの段で一致したか) | jdupes | S |
| M4-6 | **評価ハーネス**(ラベル付きデータでmAP/nDCG/Jaccard) | imagededup | M |
| M4-7 | チャンク化+float16の類似度行列(大規模AI) | imagededup | M |
| M4-8 | FastCDC(部分/破損/連結ストリームの局在化) | FastCDC | M |
| M4-9 | TMK level-1 記述子(1KB/動画) | TMK+PDQF | M |

## やらないこと(Skip)

- ViSiL本体の学習再現、Fast-PVCD Transformer、対角化CNN(GPU学習が必要で利得小)
- TMK level-2 / `.tmk` 形式(256KB/動画、flatbuffers、既存手法で代替可能)
- FastCDCの重複検出本体への導入(バイトレベル手法は再エンコードに無効)
- jdupesのシグナルソフト中断、二重フラグのpartial-onlyモード
- vidupeのJPEGモザイク保存・全体pHash設計(SSIM確認とcutEndsのみ採用)

## 依存関係と順序

1. **M1-7(キャッシュキー)を先に** → PDQ(M2-1)など指紋を増やす前に必要
2. **M1-1/M1-2/M1-3(安全設計)を先に** → 一括操作・Undoを増やす前に必要
3. M1-6(設定永続化)→ M3-5(プロファイル)/M3-2(自動選択)
4. M2-2(BK-tree)→ M2-9(KNN DB)の前に、pHash側の検索基盤を固める
5. M2-5(DP)→ M2-6(Chamfer)の順に部分一致を強化

## 進捗

完了:
- M1-7, M1-1, M1-2, M1-3(キャッシュキー / TOCTTOU / キーパー保護 / 確認+Undo+監査ログ)
- M2-3(プリハッシュ3段階), M2-2(BK-tree基盤), M2-5(対角区間基盤), M2-6(Chamfer基盤), M2-7(SSIM基盤)
- M2-8(確信度フュージョン基盤), M2-9(KNN top-k基盤), M2-10(キャッシュ保守 prune/clear/vacuum), M2-11(段階ハッシュ), M2-12(鏡像比較)
- M3-2(全コピー一括選択+移動Undo), M3-3(ペア無視リスト、GUI「Not a duplicate」), M3-4(品質スコア基盤), M3-6/8/9/11/12/13(UIポリッシュ), M3-16(参照フォルダ判定基盤), M3-18(ハードリンク置換基盤)
- 2026-12-17 の波: M1-5(dry-run操作計画), M1-8(JSON/CSVレポート), M2-1(PDQ 256bit), M2-4(デバイス考慮の並列スキャン), M2-12(0/90/180/270回転), M2-10のCLI公開(cache prune/clear/vacuum), M3-18のゴミ箱/完全削除(dry-run既定), M4-4の一部(サイズ範囲・除外パターン・深さ・隠しディレクトリ), 視覚指紋の選択(Gray/pHash/AHash/DHash/WHash/PDQ)+GUI設定行
- 2026-12-18 の波: 比較解像度・ハッシュビット長・許容度プリセット, AI全体類似(埋め込みキャッシュ), カスタムONNXモデル仕様, 音楽モード(タグ+音声内容), あいまいファイル名, フォルダダイジェスト, 全形式exact, lint(badlinks/空ファイル/空フォルダ/nonstripped/uid-gid), EXIF撮影日+creation_time, 権限一致ハードリンク, PDQ回転, 壊れたメディア検証, 評価ハーネス(mAP/NDCG/Jaccard)
- 2026-12-18 の波(走査): gitignore風パターン, マルチルート走査, originals 保護, `--files-from`(stdin), シンボリックリンク追従方針, one-file-system, 日付/拡張子/読み取り不可フィルタ, GUIの複数ルート入力とoriginalsチップ
- 2026-12-18 の波(データモデル): identityキーのキャッシュ, tombstone, DB全体照合(`--against-db`), `cache list/search/tombstone/ignored` CLI, フォルダ状態の継承(Reference/Excluded/Normal), xattrチェックサム(Unix)
- 2026-12-18 の波(GUI): スキャン進捗バーとキャンセル, Config全項目の設定UI化(下書き付き), 品質基準の並べ替え/有効化エディタ
- 2026-12-18 の波(走査追補): シンボリックリンク同梱オプション, ルート分離比較, 読み取り専用/uid/gidフィルタ, gitignoreアンカーとエスケープの完全パリティ

未完了(次):
- M2-10のinodeキー化、M3-14(ドライブ別進捗+一時停止/再開)、M4-6評価ハーネス
- パイプライン統合: 対角DP→部分一致
- GUI未配線: 比較ビューア以外の細部、読み上げ

## テスト方針

- 実動画テストは `samples/` のみ
- 純ロジックはVDFテストの移植+新規パリティテスト
- PDQはThreatExchangeのゴールデンベクターで検証
- 破壊的操作は隔離フォルダ+tempdirでテスト
