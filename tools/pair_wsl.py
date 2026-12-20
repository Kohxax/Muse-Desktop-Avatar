"""One-time registration using the official Muse Gadget SDK on Ubuntu."""

import getpass
import os
from pathlib import Path
import sys
import warnings

from musegadget import config, network, pair


def main():
    if not sys.stdin.isatty():
        sys.exit("対話型の端末で起動してください。")
    os.umask(0o077)
    state = Path.home() / ".local/state/muse-desktop"
    state.mkdir(parents=True, exist_ok=True)
    os.environ[config.STATE_DIR_ENV] = str(state)
    if (state / config.PAIRING_FILE).exists():
        print("登録済みです。")
        return
    if not network.is_online():
        sys.exit("Muse API に接続できません。")

    warnings.simplefilter("error", getpass.GetPassWarning)
    print("https://gadgets.muse.ai/  →  Account → SDK tokens")
    while True:
        token = getpass.getpass("SDK トークンを貼り付けて Enter（非表示）: ").strip()
        if not token:
            return
        os.environ[config.SDK_TOKEN_ENV] = token
        try:
            config.sdk_token()
            break
        except ValueError:
            print("トークンの形式を確認してください。")

    def opened(window):
        print(f"Muse アプリで {window.ble_name} を選択してください。待受時間は {window.timeout_s // 60} 分です。")

    try:
        result = pair.pair(on_open=opened)
    finally:
        os.environ.pop(config.SDK_TOKEN_ENV, None)
    if result.outcome == pair.PairOutcome.PAIRED:
        print("登録が完了しました。")
    else:
        print("登録が完了せずに終了しました。")


if __name__ == "__main__":
    main()
