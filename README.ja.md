# Muse Desktop

[English](README.md) | **日本語**

Windows デスクトップに自分の Meta Muse アバターを常駐させるマスコットアプリです。

- **素材の用意は不要**：通常の画像とモーションは Muse から自動取得します。自分で用意するのは、立ち寝用の専用画像を使いたい場合だけです。
- **ふれあいと生活感**：撫でる・つつく・ドラッグ移動に反応し、気ままな散歩や前面ウィンドウ避け、Muse の作業中・新着返信の気配表示を行います。
- **Windows ネイティブ動作**：WSL 2 を使うのは初回登録時のみで、普段は単体の Windows 実行ファイルだけで完結します。

## ビルド

Windows に [Rust（MSVC 版）](https://rustup.rs/) と Visual Studio Build Tools の「C++ によるデスクトップ開発」をインストールし、リポジトリ直下の PowerShell で実行します。

```powershell
cargo build --release --locked
```

この Windows ユーザーで登録済みなら、`target\release\muse-desktop.exe` を起動するだけです。

## 初回登録

### 必要なもの

- スマホの Muse アプリで設定済みのアバター
- [Muse Gadgets](https://gadgets.muse.ai/)（**Account → SDK tokens**）で発行した SDK トークン
- [WSL 2](https://learn.microsoft.com/ja-jp/windows/wsl/install) の Ubuntu（ディストリビューション名は `Ubuntu` 固定。未導入なら管理者 PowerShell で `wsl --install -d Ubuntu` を実行し初期設定）
- [usbipd-win](https://learn.microsoft.com/ja-jp/windows/wsl/connect-usb) と、Ubuntu で BLE 広告できる USB Bluetooth アダプター

> [!WARNING]
> Bluetooth アダプターを Ubuntu に渡している間は Windows から使用できません。Bluetooth 接続のキーボードやマウスを使っている場合は代替手段を用意してください。

### 1. Ubuntu で登録ツールを準備する

リポジトリ直下の PowerShell で `wsl -d Ubuntu` を実行し、開いた **Ubuntu** で以下を実行します。[公式 SDK](https://github.com/meta/muse-gadget-sdk/tree/main/linux) は登録用ソースのみを使用し、インストーラーや常駐サービスは不要です。

```bash
sudo apt update
sudo apt install git bluez linux-firmware python3-dbus python3-gi python3-cryptography python3-websockets
git clone --depth 1 https://github.com/meta/muse-gadget-sdk.git ~/muse-gadget-sdk
```

### 2. Bluetooth を Ubuntu に渡して登録する

Ubuntu を開いたまま、別の**管理者 PowerShell** で `usbipd list` を実行します。Bluetooth アダプターの `BUSID` を確認し、以下の `1-4` を実際の値に置き換えて実行します。

```powershell
$bus = "1-4"
usbipd bind --busid $bus
usbipd attach --wsl --busid $bus
```

**Ubuntu** に戻り、以下を実行します。

```bash
sudo service bluetooth start
bluetoothctl list
bluetoothctl power on
PYTHONPATH="$HOME/muse-gadget-sdk/linux/src" python3 tools/pair_wsl.py
```

- `bluetoothctl list` にコントローラーが出ない場合は、USB 接続とアダプター用ファームウェアを確認してください。
- `pair_wsl.py` は **`sudo` を付けずに**実行します。
- 案内に従って SDK トークンを貼り付け、スマホの Bluetooth をオンにして Muse アプリで表示された `MuseGadget…` を選びます。

登録が終わったら（中断した場合も同様）、先ほどの**管理者 PowerShell** で Bluetooth を Windows に戻します。

```powershell
usbipd detach --busid $bus
usbipd unbind --busid $bus
```

### 3. Windows に登録情報を取り込む

「登録が完了しました。」と表示されたら Ubuntu で `exit` を実行し、元の **PowerShell** で以下を順番に実行します。

```powershell
cargo run --release --locked -- --import-wsl
cargo run --release --locked -- --check
```

`link.register OK` が表示されたら、`target\release\muse-desktop.exe` を起動します。次回から WSL は不要です。

> [!NOTE]
> 登録情報は Windows ユーザーごとに DPAPI で暗号化保存されます。Ubuntu の `~/.local/state/muse-desktop/` にも元のファイルが残るため、共有しないでください。

## 基本操作

- **ふれあい・配置**：頭をゆっくり撫でる・お腹あたりをくすぐる・クリックでつつく・ドラッグで移動（位置は自動保存）。他ウィンドウの上端（タイトルバー付近）で離すとちょこんと座って追従します。
- **右クリックメニュー**（アバターまたは通知領域アイコン）：
  - 表示 / 非表示、お座り / 立つ、おやすみ / 起こす
  - 最前面に固定、気ままに動く、他モニターにも移動、音にのる
  - スタートアップに登録、アバターを更新、右下に戻す、終了

## カスタム素材と追加設定（任意）

エクスプローラーのアドレスバーに `%LOCALAPPDATA%\Muse-Desktop` を貼り付け、必要なファイルだけ作成します。

| ファイル | 用途と設定方法 |
| --- | --- |
| `custom\sleep.png` | 立ち寝用の静止画。`custom` フォルダーを作り、足先まで入った画像を置きます。白・黒の単色背景は自動で透過されます。優先順：`sleep.png` → `sleep.webp` → `sleep.jpg` → `sleep.jpeg`。 |
| `custom\sit.*` / `pet.*` / `lift.*` | お座り・頭撫でられ・つまみ上げ用のカスタム素材。各スロットは `.mp4`（優先）または `.png` / `.webp` / `.jpg` / `.jpeg` に対応し、白・黒の単色背景は自動で透過されます。未配置のスロットは通常モーションにフォールバックします。 |
| `outfit.txt` | Muse に伝える衣装メモ（UTF-8、先頭 120 文字。例：`白いパーカーと青いスカート`）。画像の着せ替えには使いません。 |
| `sessions.txt` | メインチャット以外の返信にも反応させる場合、対象の `session_id` を UTF-8 で 1 行 1 件ずつ記入します。 |

- 立ち寝画像を追加・変更したら、右クリックの「アバターを更新」で再読み込みし、「おやすみ」で確認できます（画像がなくても通常のアバターで眠ります）。
- `sessions.txt` の変更後は「終了」してから再起動してください。
