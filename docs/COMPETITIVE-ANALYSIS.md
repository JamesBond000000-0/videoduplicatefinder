# 類似ツール調査: videoduplicate への取り入れ提案

調査対象(すべて読み取りのみ): imagededup, difPy, VDF, viddupe, fclones, czkawka, rmlint, rdfind, fdupes, dupeGuru

## 1. 各ツールの位置づけ

| ツール | 言語 | 型 | 一言で |
| --- | --- | --- | --- |
| imagededup | Python | ライブラリ | 5種類の画像ハッシュ+CNN、評価指標まで提供 |
| difPy | Python | API/CLI/デスクトップ | 画像のMSE類似+下位コピー推奨+一括操作 |
| VDF | C# | GUI/CLI/Web | 動画の類似検出の総合ツール(オートセレクト、比較ビューア) |
| viddupe | Rust | CLI | 動画特化: 確信度フュージョン、品質スコア、ゴミ箱既定 |
| fclones | Rust | CLI | 高速な完全重複エンジン(段階ハッシュ、デバイス考慮I/O) |
| czkawka | Rust | GUI/CLI/Android | 14ツールのスイート(BK-tree画像類似、動画類似) |
| rmlint | C | CLI | 漸進的ハッシュ、削除スクリプト生成、多種lint |
| rdfind | C++ | CLI | シンプルで堅実(size→先頭/末尾→全文)、UndoableUnlink |
| fdupes | C | CLI | 古典的段階ハッシュ+ncurses削除TUI |
| dupeGuru | Python | GUI | フォルダ参照/除外の意味論、キーパー保護、セッション保存 |

## 2. 探索アルゴリズムの比較

| ツール | 段階・手法 | 特徴的な定数 |
| --- | --- | --- |
| fclones | size → 同一inode除外 → prefix → suffix → 全文 | prefix 4KiB(SSD)/16KiB(HDD)、suffixは64KiB超のみ |
| czkawka | size → inode → prehash(先頭+末尾4KiB)→ 全文 | Blake3既定、2MiBバッファ、画像はBK-tree |
| rmlint | size → 漸進的ハッシュ(初回約16KiB→×8ずつ)→ パラノイド時バイト比較 | BLAKE2b、最大256MB、ディスク順スケジューリング |
| rdfind | size → 先頭4096 → 末尾4096 → 全文sha1 | バッファ1MiB、決定論的順序 |
| fdupes | size二分木 → 部分MD5(4096)→ 全文MD5 → バイト比較 | 削除直前にdev/inode/ctime/mtime再検証 |
| viddupe | 先頭/末尾xxh3(16MiB)→ フレームpHash(10枚, 5–95%)→ Chromaprint → メタゲート | 確信度 0.9/0.7/0.6/0.2、合格0.8 |
| imagededup | 64bit画像ハッシュ or CNN埋め込み | Hamming 10、コサイン0.9、BK-tree/総当たり |
| difPy | 50×50グレーMSE(全ペア)O(n²) | 回転0/90/180/270の最小値、5000枚超でチャンク |
| dupeGuru | size → MD5部分(16KiB@16KiB)→ 全文 or サンプル | 画像は15×15ブロック平均色+回転8種 |
| VDF | 32×32グレー ± pHashクォーラム、音声部分一致、AI | クォーラム60%、類似度96% |

**我々の現状**: 完全重複はblake3全文のみ。類似は32×32グレー+pHash全ペアO(n²)。音声部分一致とDINOv2は実装済み。

## 3. UI/UX パターン(競合が共通して持つもの)

1. **キーパー/参照行の保護**(dupeGuru, VDF): グループごとに「残す1本」を固定し、一括削除でも消えない保証。
2. **自動選択ポリシー+Undo**(VDF): 品質基準で一括選択し、`Ctrl+Z` で戻せる。
3. **否定的フィードバックの永続化**(dupeGuruのペア無視リスト、VDFのグループブラックリスト): 誤検出が再スキャンで甦らない。
4. **比較サーフェス**(VDFのサムネイル比較+差分表示、dupeGuruの詳細ドック、imagededupのplot、difPyのビューア): 判断の根拠を見せる。
5. **明示的で確認可能な破壊的操作**: 削除オプション(ゴミ箱/完全削除/リンク置換)、ドライラン、監査ログ。
6. **セッションの保存/復元**(dupeGuru, VDF): 長時間スキャンのレビューを分断できる。
7. **スキャンプロファイル**(VDF): ユーザーは「編集されたコピーを探す」を選ぶ。アルゴリズムのノブは見せない。
8. **ドライブ別進捗+一時停止/再開**(VDF, czkawkaの段階名+停止ボタン)。
9. **設定検索とショートカット再割当**(VDF)。
10. **列の表示/並べ替え/保存**(dupeGuru, VDF)。

## 4. 安全性パターン(破壊操作)

- **削除直前の再検証**: fdupesはdev/inode/ctime/mtime/size、rmlintは`cmp`で再比較。
- **取り消し可能な削除**: rdfindはrename→unlink、失敗時renameで復元。
- **dry-run既定 + `--apply`**: viddupe、fclones(`--dry-run`)、rdfind。
- **ゴミ箱が既定**: viddupe(`--hard-delete`で完全削除)。
- **削除ログ**: viddupeのCSV、fdupesの`-l`。
- **操作前ロック**: fclones。
- **リンク置換**: hardlink/symlink/reflinkで容量だけ回収(rmlint, rdfind, czkawka, fclones)。

## 5. 機能カタログ(我々にないもの)

| 機能 | 出典 |
| --- | --- |
| 参照フォルダモード(マスターを保護) | czkawka, dupeGuru |
| レプリケーション数クエリ(unique / keep N / under-replicated) | fclones |
| ハードリンク検出・折り畳み | fclones, rmlint, rdfind, fdupes |
| reflink/COW重複排除 | rmlint, fclones, czkawka |
| ディレクトリ重複排除 | rmlint, VDF(間接) |
| 空ファイル/壊れファイル等のlint | rmlint, czkawka |
| xattr/リプレイキャッシュ | rmlint |
| キャッシュ保守(readonly/prune/clear/vacuum) | fdupes |
| 増分スキャン(スタンプ) | rmlint |
| 除外/再包含の順序ルール | fdupes, rmlint |
| JSON/CSV/stdinレポートパイプライン | fclones, VDF, viddupe |
| 評価ハーネス(mAP/nDCG/Jaccard) | imagededup |
| 回転・鏡像不変 | czkawka, difPy |
| セッション保存/結果のimport/export | dupeGuru, VDF |
| データベースエディタ | VDF |
| カスタム外部コマンド(`%d`/`%r`) | dupeGuru |

## 6. 我々のツールが既に優る点

- 動画の**類似**検出(32×32グレー+pHashクォーラム)は、完全重複のみのC系ツールより高機能。
- **音声指紋による部分クリップ検出**をChromaprint相当の自前パイプラインで実装(C系・Rust系の競合には同等以上のものがない。czkawkaはrusty_chromaprint、viddupeはfpcalc依存)。
- **DINOv2 ONNXによる視覚部分一致**はVDF以外の競合にない。
- Rust製の単一バイナリCLI+egui GUI、SQLiteキャッシュ(imagededup/difPy/dupeGuruはPython、C系はCLIのみ)。
- グループ検証に**デイジーチェーン分割**を持つ(単純な推移的クラスタリング以上の精度)。

## 7. 取り入れる優先トップ15

| # | 提案 | 領域 | 根拠・理由 | 目安 |
| --- | --- | --- | --- | --- |
| 1 | **グループごとのキーパー保護 + 自動選択ポリシー + Undo** | UI/安全 | 一括操作の誤削除を構造的に防ぐ。dupeGuru/VDFの共通核 | 中 |
| 2 | **BK-tree/VP-treeでpHash近傍検索**(全ペア比較をやめる) | アルゴリズム | ライブラリ増加に対する最大のスケーリング改善。czkawka | 小〜中 |
| 3 | **先頭+末尾プリハッシュ**(sizeの次、全文blake3の前) | アルゴリズム | 小さな読み取りで大半を除外。fclones/czkawka/rdfind/fdupes | 小 |
| 4 | **削除の安全設計**: 直前再検証+trash既定+dry-run+監査ログ | 安全 | 取り返しのつかない操作を排除。viddupe/fdupes/rdfind/rmlint | 中 |
| 5 | **デバイス種別に応じた並列度**(HDDはシーケンシャル1本) | 性能 | シークスラッシング回避。fclones/rmlint | 小 |
| 6 | **キャッシュをinode+チャンク+mtimeでキー化 + 保守コマンド**(prune/clear/vacuum) | データ | 移動・リネームで無効化されない。fclones/fdupes | 中 |
| 7 | **参照フォルダモード**(マスターを保護) | 機能 | 「ここは正本、他は重複だけ報告」。czkawka/dupeGuru | 小 |
| 8 | **品質スコア+推奨キープ+自動キープ**(best/oldest/newest) | UI/機能 | どれを残すかの判断を補助。viddupe/difPy | 中 |
| 9 | **ペア無視リスト/ブラックリストの永続化** | UI | 誤検出の再発を防ぐ。dupeGuru/VDF | 小 |
| 10 | **比較ビューア**(サムネイル並列/差分、詳細メタデータ表) | UI | 判断根拠の提示。VDF/dupeGuru/imagededup | 中 |
| 11 | **確信度フュージョンと検出根拠の表示**(gray/pHash/audio/AIの重み) | アルゴリズム/UI | クラスタへの信頼を説明可能に。viddupe | 中 |
| 12 | **スキャンプロファイル(意図で命名)+設定検索** | UI | アルゴリズムのノブを見せない。VDF | 小 |
| 13 | **結果のJSON/CSVエクスポート + セッション保存** | 機能 | レビューを分断・外部化できる。fclones/VDF/dupeGuru | 小 |
| 14 | **ドライブ別進捗+一時停止/再開+段階名** | UI | 長時間スキャンの正直なフィードバック。VDF/czkawka | 中 |
| 15 | **評価ハーネス**(ラベル付きデータでmAP/precision/recall) | 品質 | しきい値の客観調整。imagededup | 中 |

補欠(状況に応じて): 回転不変比較(czkawka/difPy)、漸進的ハッシュ(rmlint)、増分スキャン(rmlint)、ハードリンク/reflink置換(rmlint/rdfind/czkawka)、レプリケーション数クエリ(fclones)、チャンク化+float16類似度行列(imagededup)。

## 8. 前提の注意

- 競合の多くは**完全重複**(C系)か**画像のみ**(Python系)。動画の類似・部分一致はVDF・czkawka・viddupeが主な比較対象。
- 我々の中核アルゴリズム(グレー+pHash、音声部分一致、DINOv2)は既に競合と同等以上。ギャップは主に**クリーンアップUX、レポート、評価、検索のスケーリング**。
- ライセンス: 参照元VDFはAGPL-3.0。アイデアは自由だが、コードを移植する場合はAGPL-3.0を継承する。
