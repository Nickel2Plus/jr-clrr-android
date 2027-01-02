# Android で使う

Android 版は、デスクトップ版と同じ Rust の受信処理と画面を Tauri 2 で Android アプリにしたものです。
Android では SoapySDR を使えないため、**同じ端末で動く rtl_tcp ドライバーアプリ**が USB の RTL-SDR を開き、
`127.0.0.1` の RTL-TCP サーバーとして IQ を渡します。このアプリはその RTL-TCP に接続して受信します。

## 必要なもの

- Android 8.0 以降の arm64 端末（USB ホスト / OTG 対応）
- RTL-SDR ドングルと OTG ケーブルまたはアダプター
- **SDR Driver**（Martin Marinov 作、パッケージ名 `marto.rtl_tcp_andro`）。Google Play または F-Droid から入手します。
  RTL-SDR Blog V4 に対応しています。

## APK のビルド

GitHub Actions の「Android」ワークフローを手動実行すると、arm64 の APK を Actions の成果物として作ります。

1. このリポジトリを GitHub で fork し、Actions を有効にします。
2. Actions →「Android」→「Run workflow」を実行します。
3. 完了したら成果物 `jr-receiver-android-arm64` をダウンロードし、中の APK を端末に入れます（提供元不明のアプリのインストールを許可）。

APK は署名済みです。リポジトリの Secrets に `ANDROID_KEYSTORE_BASE64`（keystore を base64 にしたもの）、
`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS` を登録すると、毎回同じ鍵で署名するので上書き更新できます。
登録しない場合は実行ごとに使い捨ての鍵で署名するため、新しい APK を入れる前に古いものをアンインストールしてください（設定も消えます）。

keystore の作成例：

```sh
keytool -genkeypair -keystore release.jks -alias jr-receiver -keyalg RSA -keysize 4096 -validity 10000
base64 -w0 release.jks   # 出力を ANDROID_KEYSTORE_BASE64 に登録
```

ローカルでビルドする場合は、Android SDK・NDK・JDK 17 を入れ、`NDK_HOME` を設定してから
`rustup target add aarch64-linux-android` の後、次を実行します。

```sh
npm ci
npm install --no-save "@tauri-apps/cli@^2"   # ビルド中に Gradle が npm run tauri を呼び出すため
npm run tauri -- android init
cp src-tauri/android/MainActivity.kt src-tauri/gen/android/app/src/main/java/io/jrradio/receiver/MainActivity.kt
npm run tauri -- android build --apk --target aarch64 --config '{"bundle":{"active":true}}'
```

## 使い方

1. RTL-SDR を端末に接続します。
2. アプリの設定ボタンを開きます。入力方式は RTL-TCP だけで、接続先は `127.0.0.1`・`1234` が入っています。
3. 「受信を開始」を押します。アプリが SDR Driver を呼び出し（画面が一瞬切り替わります）、準備ができてから受信を始めます。
   USB の使用許可を求められたら許可します。以降の操作はデスクトップ版と同じです。

SDR Driver は 1 回の起動につき 1 回の接続だけを受け付け、停止すると終了します。そのため受信を開始するたびに呼び出しています。
別の端末・PC の rtl_tcp に接続する場合は、IP アドレスとポートを書き換えると、SDR Driver を呼び出さずに直接接続します。

## アナログ受信（試験中）

画面上部の「アナログ受信（試験）」で、TC列警・Cタイプ・構内・入換を受信できます（Android 版のみ）。
接続先（IP アドレス・ポート）、周波数補正、ゲインは、デジタル受信の設定をそのまま使います。
デジタル受信とアナログ受信は同時には使えません。
ゲインを空欄にすると、デジタル受信と同じく、最大ゲインから始めて入力が飽和（クリップ）している間だけ段階的に下げます
（チューナー任せの自動ゲインは入力を飽和させ、弱い波が埋もれたり、ほかの波への漏れが増えたりするため）。
現在の段は「ゲイン自動（27/29段）」のように表示します。

- TC列警：「接近放送」「動作確認音（何秒前）」「信号なし」を表示し、動作確認音も鳴らします。
- Cタイプ・構内・入換：通話が始まった波を自動で鳴らします。波のボタンをタップすると、その波に固定します（もう一度タップで自動に戻る）。

処理は自作ラズパイ受信機の analog_engine.py と channelize.rs を Rust に移したもので、
同じ録音データでは判定・音声ともに Python 版と一致することを確かめています
（`cargo run -p analog --release --example replay -- tc 録音.cu8 出力名`）。
受信した電波の録音（.cu8）は、電波法により内容を他人に漏らせないため、リポジトリに入れないでください。

## Android 版の制限

- 入力は RTL-TCP のみです。SoapySDR デバイスと IQ WAV ファイルの入力は使えません。
- 外部プリセットファイルの読み込みと、保存先フォルダーの選択はできません（Android のファイル選択はパスではなく `content://` を返すため）。
  録音・データは既定の保存先 `Android/data/io.jrradio.receiver/files/Music/JR Conventional-line Radio Receiver/Recordings` に保存します。
  PC と USB 接続すると取り出せます。
- 受信中は通知に「受信中」と表示され、画面を消したりほかのアプリに切り替えたりしても、受信・音声・録音が続きます。
  初回の受信開始時に通知の許可を求められます（許可しなくても受信は続きますが、通知は表示されません）。
  最近使ったアプリの一覧からこのアプリを消すと、受信も終わります。
- 22 波の同時復調は端末の CPU に負荷がかかります。「処理欠落」が増える場合は、受信する波を減らしてください。
