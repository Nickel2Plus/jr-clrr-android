# JR Conventional-line Radio Receiver for Android(JR 在来線デジタル列車無線受信アプリ for Android)

オリジナルバージョン: **v1.8.0**
原作者: KIRISHIKI Yudai

KIRISHIKI Yudai氏制作「JR 在来線デジタル列車無線受信アプリ」のAndroid版Buildです。
このReadmeでは、オリジナルからの変更点のみを掲載します。

## インストール
[Releases](../../releases) から最新の APK をダウンロードしてインストールしてください。
使い方は [docs/ANDROID.ja.md](docs/ANDROID.ja.md) を参照してください。

### 自分でビルドする場合
このリポジトリを fork し、Actions の「Android」ワークフローを実行すると APK を作れます。
Releases の APK とは署名が異なるため、両者を上書き更新し合うことはできません。

## オリジナルからの変更点

### Android 対応
- Tauri 2 のモバイル向けビルドに対応しました（アプリ本体をライブラリ化し、Android 用の起動口を追加）。
- Android では SoapySDR を使わずにビルドします。RTL-SDR は同じ端末の **SDR Driver**（`marto.rtl_tcp_andro`）が USB で開き、`127.0.0.1:1234` の RTL-TCP として受信します。
- 対象は Android 8.0 以降の arm64 端末です。

### Android 版の画面
- 入力方式は RTL-TCP のみです。接続先の初期値は `127.0.0.1:1234` です。
- 設定画面に「SDR Driver を起動」ボタンを追加しました。中心周波数・サンプルレート・周波数補正をドライバーに渡して起動します。
- 外部プリセットファイルの読み込みと、保存先フォルダーの選択ボタンは表示しません（Android のファイル選択がパスを返さないため）。保存先は入力欄に直接書けます。
- ステータスバー・ナビゲーションバー・画面の切り欠きと重ならないように表示します。
- 受信中は画面を消しても、ほかのアプリに切り替えても、受信と音声が続きます（通知に「受信中」と表示します）。

### ビルド
- GitHub Actions に、arm64 の署名済み APK を作る「Android」ワークフロー（手動実行）を追加しました。
  - Repository secret の `ANDROID_KEYSTORE_BASE64`・`ANDROID_KEYSTORE_PASSWORD`・`ANDROID_KEY_ALIAS` があれば、その鍵で署名します。
  - Gradle のダウンロードをキャッシュし、配布サーバーの一時的なエラー（HTTP 429 など）では自動で再試行します。
- `package.json` に `tauri` スクリプトを追加しました（Android のビルド中に Gradle が呼び出すため）。

### ドキュメント
- Android でのビルド方法・使い方・制限を [docs/ANDROID.ja.md](docs/ANDROID.ja.md) にまとめました。

## ライセンス
オリジナルと同じ MIT License です（Copyright (c) 2026 KIRISHIKI Yudai）。



