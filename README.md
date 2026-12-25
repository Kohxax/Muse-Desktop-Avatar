# Muse Desktop

**English** | [日本語](README.ja.md)

A lightweight Windows desktop mascot that brings your Meta Muse avatar onto your desktop.

- **Zero asset prep required**: Your avatar image and animations are fetched automatically from Muse. You only need to provide a file if you want a custom standing-sleep image.
- **Interactive & alive**: Pet, poke, and drag your avatar anywhere; it strolls around, dodges foreground windows, and reacts when Muse is working or replies.
- **Native Windows runtime**: WSL 2 is only needed once during initial pairing. Normal use runs as a standalone Windows binary.

> [!NOTE]
> The current UI menus and pairing script prompts are in Japanese.

## Build

Install [Rust (MSVC)](https://rustup.rs/) and Visual Studio Build Tools (**Desktop development with C++**) on Windows, then run the following in PowerShell from the repository root:

```powershell
cargo build --release --locked
```

If this Windows user is already registered, launch `target\release\muse-desktop.exe`.

## First-Time Setup

### Prerequisites

- A Muse avatar configured in the Muse mobile app
- An SDK token from [Muse Gadgets](https://gadgets.muse.ai/) (**Account → SDK tokens**)
- [WSL 2](https://learn.microsoft.com/en-us/windows/wsl/install) with the distribution named **`Ubuntu`** (fixed name). If not installed, run `wsl --install -d Ubuntu` in an elevated PowerShell and finish initial setup.
- [usbipd-win](https://learn.microsoft.com/en-us/windows/wsl/connect-usb) and a USB Bluetooth adapter capable of BLE advertising on Ubuntu

> [!WARNING]
> While the Bluetooth adapter is attached to Ubuntu, Windows cannot use it. Have a wired or non-Bluetooth fallback ready if you use a Bluetooth keyboard or mouse.

### 1. Prepare pairing tools on Ubuntu

From the repository root in PowerShell, open Ubuntu with `wsl -d Ubuntu` and run the commands below. Only the pairing source from the [official SDK](https://github.com/meta/muse-gadget-sdk/tree/main/linux) is used—no installer or background daemon is needed.

```bash
sudo apt update
sudo apt install git bluez linux-firmware python3-dbus python3-gi python3-cryptography python3-websockets
git clone --depth 1 https://github.com/meta/muse-gadget-sdk.git ~/muse-gadget-sdk
```

### 2. Pass Bluetooth to Ubuntu and pair

Keep Ubuntu open. In a separate **elevated PowerShell**, run `usbipd list`, find your Bluetooth adapter's `BUSID`, and replace `1-4` below:

```powershell
$bus = "1-4"
usbipd bind --busid $bus
usbipd attach --wsl --busid $bus
```

Return to **Ubuntu** and run:

```bash
sudo service bluetooth start
bluetoothctl list
bluetoothctl power on
PYTHONPATH="$HOME/muse-gadget-sdk/linux/src" python3 tools/pair_wsl.py
```

- If `bluetoothctl list` shows no controller, check the USB connection and adapter firmware.
- Run `pair_wsl.py` **without `sudo`**.
- Follow the prompt to paste your SDK token, enable Bluetooth on your phone, and select the displayed `MuseGadget…` device in the Muse app.

Once pairing finishes (or if you cancel), return the adapter to Windows in the **elevated PowerShell**:

```powershell
usbipd detach --busid $bus
usbipd unbind --busid $bus
```

### 3. Import credentials into Windows

After `登録が完了しました。` appears, run `exit` in Ubuntu, then run these commands in the original **PowerShell**:

```powershell
cargo run --release --locked -- --import-wsl
cargo run --release --locked -- --check
```

Once `link.register OK` is printed, launch `target\release\muse-desktop.exe`. WSL is no longer required.

> [!NOTE]
> Credentials are encrypted per Windows user via DPAPI. The original pairing files remain in Ubuntu at `~/.local/state/muse-desktop/`—do not share them.

## Usage

- **Interact**: Slowly pet the head, tickle around the body, click to poke, and drag to reposition (position is saved automatically). Drop near another window's top edge to perch and sit on it.
- **Right-click** the avatar or system tray icon to access the menu:
  - Show / Hide (`表示` / `非表示`), Sit automatically when idle (`通常時もお座りする`), Sleep / Wake (`おやすみ` / `起こす`)
  - Always on top (`最前面に固定`), Autonomous movement (`気ままに動く`), Move across monitors (`他モニターにも移動`), Vibe to audio (`音にのる`)
  - Launch at startup (`スタートアップに登録`), Update avatar (`アバターを更新`), Reset to bottom-right (`右下に戻す`), Exit (`終了`)

## Optional Customization

Open `%LOCALAPPDATA%\Muse-Desktop` in File Explorer and create only the files you need:

| File | Purpose & Format |
| --- | --- |
| `custom\sleep.png` | Custom standing-sleep still. Create a `custom` folder and place a full-body image (including feet). Solid white or black backgrounds are removed automatically. Priority order: `sleep.png` → `sleep.webp` → `sleep.jpg` → `sleep.jpeg`. |
| `custom\sit.*` / `pet.*` / `lift.*` | Custom assets for sitting, head-petted, and dragged/lifted poses. Each slot accepts `.mp4` (priority) or `.png` / `.webp` / `.jpg` / `.jpeg` with automatic white/black background removal. Missing slots fall back to default animations. |
| `outfit.txt` | Short outfit note shared with Muse (UTF-8, first 120 characters; e.g., `White hoodie and blue skirt`). Does not change avatar visuals. |
| `sessions.txt` | Additional `session_id` values (UTF-8, one per line) to react to replies outside the main chat. |

- After adding or replacing a sleep image, right-click → **Update avatar** (`アバターを更新`) and test with **Sleep** (`おやすみ`). Without a custom image, the default avatar is used.
- After editing `sessions.txt`, choose **Exit** (`終了`) and relaunch the app.
