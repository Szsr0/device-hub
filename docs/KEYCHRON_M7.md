# Keychron M7 1K

Device HUB は USB HID Feature Report を使って M7 の DPI、ポーリングレート、LOD、
モーション同期、直線補正、リップル制御、スクロール方向、デバウンス、ボタン割り当てを
扱います。ファームウェア情報とバッテリー残量も読み取ります。

| 接続 | VID:PID | HID usage page / usage | 確認状況 |
| --- | --- | --- | --- |
| M7 1K USB 有線 | `3434:D044` | `008C:0001` | Windows で HID インターフェースを列挙済み。実機通信は未検証 |
| 1K USB-A レシーバー | `3434:D030` | `008C:0001` | 公開資料に基づく実装。実機未検証 |
| 1K USB-C レシーバー | `3434:D031` | `008C:0001` | 公開資料に基づく実装。実機未検証 |

対応範囲は 1K モデルの上記接続方式です。8K 版、Bluetooth、マクロ編集、オンボード
プロファイルの切り替えは未対応です。アプリ別設定は Device HUB が PC に保存します。

## Windows で起動する

Windows x64 とリポジトリが指定する Rust が必要です。

```powershell
cargo run --release --locked -p device-hub
```

Keychron Launcher のタブを閉じて M7 を接続し、Device HUB の一覧からマウスを選びます。
2.4 GHz 接続では、M7 を動かしてからレシーバーを選びます。

## アプリごとに設定を変える

1. 「自動化」→「設定プロファイル」で M7 を対象に、通常用とアプリ用のプロファイルを作成します。
2. 対象のプロファイルで「録画」を開始し、M7 の画面で DPI などを変更してから録画を終了します。
   「現在の設定を記録」では DPI と性能設定をまとめて登録できます。ボタン割り当ては録画で登録します。
3. 「ルールを追加」で実行ファイルと M7 を選び、前面時にアプリ用、離脱時に通常用を指定します。
   例として After Effects は `AfterFX.exe`、VALORANT は `VALORANT-Win64-Shipping.exe` を使用します。
4. ウィンドウを閉じた後にも切り替える場合は、アプリ設定で「閉じたらトレイに常駐」をオンにします。

## 1K Feature Report

| Report ID | 方向 | コマンド | 用途 |
| --- | --- | --- | --- |
| `51` | 読み取り | `03` | レシーバーにペアリング済みの VID/PID |
| `51` | 読み取り | `04`, `06`, `07` | ファームウェア、接続状態とバッテリー、ポーリングレート |
| `52` | 読み取り | `67`, `61`, `62` | DPI とセンサー、ボタンの機能タイプ、ボタンの割り当て |
| `51` | 書き込み | `40`–`43` | DPI、ポーリング、センサー、デバウンス |
| `52` | 書き込み | `52` | ボタンの割り当て |

バイトは 16 進表記です。Windows の HID 呼び出しには report ID 込み 65 バイトの
バッファを渡します。レシーバー経由で設定を送る前に、`51 03` のペアリング先が
`3434:D044` であり、`51 06` の接続ビットが立っていることを確認します。
レシーバーの入力 `54 E4 00` は書き込み受理、`54 E4 01` は読み取り応答の準備完了を示します。
DPI とセンサーの書き込みは現在値を取得して変更対象を更新し、書き込み後に読み戻します。

出典は [Engine for Keychron の 1K プロトコル記録](https://github.com/ernestnurma/engine-for-keychron#protocol-notes)、
[Keychron Launcher の公開プロトコル解析](https://github.com/impact112/keychronctl/blob/main/docs/PROTOCOL.md)、
[M7 の公式仕様](https://www.keychron.com/products/keychron-m7-wireless-mouse) です。
